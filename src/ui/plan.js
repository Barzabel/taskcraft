// A dialog outside the drawer keeps the draft intact when polling redraws the task.
window.TaskCraftPlan = ({ $, h, state, postJson, priorityInfo, refreshTasks, schedule, openDrawer, current }) => {
  const dialog = $('plan-dialog'), form = $('plan-form'), text = $('plan-text');
  const verify = $('plan-verify'), source = $('plan-source'), submit = $('plan-submit');
  const edit = $('plan-edit'), close = $('plan-close'), error = $('plan-error');
  let target, proposal, busy = false;

  function mode() {
    $('plan-mode').textContent = verify.checked
      ? 'Под каждым пунктом укажите точный вывод отдельной строкой с отступом «Ожидается: 90».'
      : 'Подзадачи останутся в бэклоге. Ожидаемый результат сохранится в описании.';
  }
  function message(value = '') {
    error.hidden = !value;
    error.textContent = value;
  }
  function editing() {
    proposal = null;
    $('plan-title').textContent = 'Подзадачи из плана';
    $('plan-fields').hidden = false;
    $('plan-preview').hidden = edit.hidden = true;
    source.hidden = !target.source || !!text.value;
    submit.textContent = 'Предпросмотр';
    message();
    mode();
  }
  function render(plan) {
    proposal = plan;
    $('plan-fields').hidden = true;
    $('plan-preview').hidden = false;
    $('plan-title').textContent = plan.applied ? 'Подзадачи созданы' : 'Проверьте подзадачи';
    $('plan-destination').textContent = plan.project + ' · #' + plan.parent + ' ' + plan.parent_subject;
    const count = plan.rows.length;
    const noun = count >= 11 && count <= 14 ? 'подзадач' :
      count % 10 === 1 ? 'подзадача' : [2,3,4].includes(count % 10) ? 'подзадачи' : 'подзадач';
    $('plan-summary').textContent = count + ' ' + noun +
      (plan.verify ? ' с проверкой' : ' в бэклоге') + ' · ' + priorityInfo(plan).label + ' приоритет';
    $('plan-omitted').hidden = !plan.skipped_lines.length;
    $('plan-omitted').textContent = 'Пропущены выполненные пункты в строках ' + plan.skipped_lines.join(', ');
    $('plan-rows').replaceChildren(...plan.rows.map(row => {
      const title = h(plan.applied ? 'button' : 'strong', { text: row.subject });
      if (plan.applied) {
        title.type = 'button';
        title.className = 'link-action';
        title.onclick = () => {
          if (!current(plan.project, plan.parent) || !state.byId.has(row.id)) {
            message('Обновите доску и откройте подзадачу #' + row.id + ' в проекте «' + plan.project + '».');
            return;
          }
          dialog.close();
          openDrawer(row.id);
        };
      }
      return h('li', {}, h('span', { class:'line-id', text:'#' + row.id }),
        h('div', {}, title,
          row.description ? h('p', { text:row.description }) : null,
          row.expected ? h('p', {}, 'Ожидается ', h('code', { text:row.expected })) : null,
          row.blocked_by.length ? h('p', { class:'plan-after',
            text:'После ' + row.blocked_by.map(id => '#' + id).join(', ') }) : null));
    }));
    $('plan-rows').scrollTop = 0;
    const free = plan.rows.filter(row => !row.blocked_by.length).map(row => '#' + row.id);
    $('plan-action').textContent = plan.applied
      ? 'Откройте подзадачу по названию или вернитесь к исходной задаче.'
      : plan.verify ? (free.length === count ? 'Можно будет сразу приступить к работе.'
        : 'Сначала можно взять ' + (free.length <= 5 ? free.join(', ') : free.length + ' из ' + count) +
          '. Остальные откроются по мере выполнения плана.') + ' Агенты запускаются отдельно.'
                    : 'Передать подзадачи в работу можно позже.';
    edit.hidden = plan.applied;
    submit.textContent = plan.applied ? 'К задаче #' + plan.parent : plan.verify ? 'Передать в очередь' : 'Создать в бэклоге';
    dialog.scrollTop = 0;
  }
  function setBusy(value) {
    busy = value;
    form.setAttribute('aria-busy', String(value));
    for (const control of [submit, edit, close, source, verify, text]) control.disabled = value;
  }
  verify.onchange = mode;
  text.oninput = () => {
    source.hidden = !target.source || !!text.value;
    message();
  };
  source.onclick = () => {
    text.value = target.source;
    source.hidden = true;
    text.setSelectionRange(0, 0);
    text.scrollTop = 0;
    text.focus();
  };
  edit.onclick = () => { editing(); text.focus(); };
  close.onclick = () => dialog.close();
  dialog.oncancel = e => { if (busy) e.preventDefault(); };
  dialog.onclose = () => {
    if (dialog.open) return;
    if (target && current(target.project, target.id)) $('new-plan')?.focus({ preventScroll:true });
    form.reset();
    $('plan-rows').replaceChildren();
    target = proposal = null;
  };
  form.onsubmit = async e => {
    e.preventDefault();
    if (busy) return;
    if (proposal?.applied) { dialog.close(); return; }
    const { project, id } = target;
    if (!current(project, id)) {
      message('Задача больше не открыта. Скопируйте план и проверьте исходную задачу.');
      return;
    }
    const input = { text:text.value, verify:verify.checked };
    if (proposal) input.apply = proposal.token;
    message();
    setBusy(true);
    try {
      const result = await postJson('/api/tasks/' + id + '/plan?project=' + encodeURIComponent(project), input);
      if (!result || result.project !== project || result.parent !== id ||
          result.applied !== !!input.apply || (!result.applied && !result.token)) {
        throw Object.assign(new Error('Некорректный ответ доски.'), { network:true });
      }
      render(result);
      if (result.applied) {
        if (current(project, id)) await refreshTasks();
        schedule(0);
      }
    } catch (err) {
      // A lost response must never replay a write automatically.
      editing();
      message(err.network ? input.apply
        ? 'Связь прервалась. Перед повтором проверьте подзадачи в карточке.'
        : 'Не удалось получить предпросмотр. Проверьте соединение и попробуйте ещё раз.'
        : err.message);
    } finally {
      setBusy(false);
      if (dialog.open) (proposal ? submit : text).focus({ preventScroll:true });
      if (dialog.open && !error.hidden) {
        const line = /^Строка (\d+)\./.exec(error.textContent);
        if (line) {
          const parts = text.value.split('\n'), index = Number(line[1]) - 1;
          const start = parts.slice(0, index).join('\n').length + (index ? 1 : 0);
          text.setSelectionRange(start, start + (parts[index] || '').length);
        }
        error.scrollIntoView({ block:'nearest' });
      }
    }
  };
  return task => {
    target = { project:state.project, id:task.id, source:task.result || task.description || '' };
    $('plan-destination').textContent = target.project + ' · #' + task.id + ' ' + task.subject;
    source.textContent = task.result ? 'Вставить результат' : 'Вставить описание';
    form.reset();
    editing();
    dialog.showModal();
    text.focus();
  };
};
