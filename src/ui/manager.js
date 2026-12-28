// Launch controls are specific to the parent named by the local operator.
// The browser never supplies a profile, command, path or child list.
window.TaskCraftManager = ({ $, h, state, postJson, refreshTasks, schedule, refreshFamily, workTypes, current }) => {
  const dialog = $('manager-dialog'), form = $('manager-form'), rows = $('manager-rows');
  const confirm = $('manager-confirm'), reload = $('manager-reload'), close = $('manager-close');
  const summary = $('manager-summary'), note = $('manager-note'), error = $('manager-error');
  const accessNote = $('manager-access');
  const phases = {
    starting: 'Запуск менеджера', running: 'В работе', stopping: 'Остановка',
    summarizing: 'Менеджер готовит сводку', done: 'Сводка готова', stopped: 'Запуск остановлен',
    failed: 'Сводка не сохранена. Проверьте историю задачи', needs_attention: 'Сводка готова, есть ошибки',
  };
  const labels = {
    waiting: 'В очереди', running: 'В работе', completed: 'Выполнено', handed_off: 'Передано дальше',
    unavailable: 'Условия изменились', blocked: 'Заблокировано', failed: 'Ошибка',
    needs_review: 'Проверьте историю', cancelled: 'Остановлено', not_started: 'Не запускалось',
  };
  const roles = { developer: 'Разработчик', analyst: 'Аналитик', designer: 'Дизайнер', tester: 'Тестировщик' };
  const issues = ['unavailable', 'failed', 'blocked', 'needs_review'];
  const active = () => ['starting', 'running', 'summarizing', 'stopping'].includes(state.manager?.run?.phase);
  const forTask = task => state.manager?.parent === task.id ? state.manager : null;
  const url = t => '/api/tasks/' + t.id + '/manager?project=' + encodeURIComponent(t.project);
  const reserve = n => n ? ' · резерв ' + (n / 1e6).toLocaleString('ru-RU', { maximumFractionDigits:6 }) + ' $' : '';
  let target, token, busy = false;

  function detail(parent, id) {
    const row = forTask(parent)?.run?.steps.find(s => s.id === id);
    if (!row) return null;
    const skipped = row.reason && 'При запуске пропущена · ' + row.reason;
    return h('span', { class: 'family-detail' + (issues.includes(row.state) ? ' manager-issue' : ''),
      text: skipped || row.profile + ' · ' + (labels[row.state] || row.state) });
  }
  function panel(task) {
    const info = forTask(task);
    if (!info) return null;
    const run = info.run, running = active();
    const planned = run?.steps.filter(s => s.profile) || [];
    const finished = planned.filter(s => ['completed', 'handed_off'].includes(s.state)).length;
    const text = run ? phases[run.phase] + ' · поручений ' + finished + ' из ' + planned.length :
      'Менеджер · ' + info.agent_id;
    const button = h('button', { type:'button', id:'manager-action', class:'link-action',
      'aria-haspopup': running ? null : 'dialog', disabled: run?.phase === 'stopping',
      text: running ? 'Остановить' : 'Запустить менеджера' });
    const warning = h('p', { class:'form-error', role:'alert', hidden:true });
    button.onclick = async () => {
      if (!running) return open(task);
      button.disabled = true;
      const t = { project:state.project, id:task.id };
      try {
        await postJson(url(t), { action:'stop', run_id:run.run_id });
      } catch (e) {
        warning.hidden = false;
        warning.textContent = e.network ? 'Проверьте, остановился ли запуск.' : e.message;
        button.disabled = false;
      }
      schedule(0);
    };
    return h('div', { class:'manager-panel' },
      h('div', { class:'family-summary' }, h('span', { role:'status', text }), button),
      run?.summary ? h('p', { id:'manager-report', text:run.summary }) : null, warning);
  }

  function render(result) {
    const { plan, profiles } = result;
    token = result.token;
    const assigned = plan.steps.filter(s => s.profile).map(s => profiles[s.profile]);
    const count = assigned.length;
    $('manager-destination').textContent = target.project + ' · #' + plan.parent + ' ' + plan.subject;
    summary.textContent = plan.blocked || (count
      ? 'К запуску — ' + count + ' из ' + plan.steps.length
      : 'Нет доступных подзадач. Проверьте тип работы и очередь.');
    const risks = [];
    if (assigned.some(p => p.sandbox === 'workspace-write')) risks.push('Разрешена запись в рабочую папку.');
    if (assigned.some(p => !p.sandbox)) risks.push('Проверьте разрешения Qwen в режиме auto.');
    accessNote.hidden = !risks.length || !token;
    accessNote.textContent = risks.join(' ');
    rows.replaceChildren(...plan.steps.map(step => {
      const p = step.profile && profiles[step.profile];
      const access = !p ? null : p.sandbox === 'read-only' ? 'Только чтение' :
        p.sandbox === 'workspace-write' ? 'Разрешена запись в рабочую папку' : 'Qwen в режиме auto';
      const name = p && (p.agent_id === step.profile ? step.profile : p.agent_id + ' (' + step.profile + ')');
      return h('li', { 'data-skip': !p }, h('span', { class:'line-id', text:'#' + step.id }),
        h('div', {}, h('strong', { text:step.subject }),
          h('p', { text:p ? roles[p.role] + ' · ' + name + ' · ' + p.client : 'Пропуск · ' + step.reason }),
          p ? h('p', { class:p.sandbox === 'read-only' ? '' : 'manager-access',
            text:access + (p.verification ? ' · с проверкой' : '') +
              (p.handoff_to ? ' · далее ' + (workTypes[p.handoff_to] || p.handoff_to) : '') +
              reserve(p.reserve_microusd) }) : null));
    }));
    rows.scrollTop = 0;
    rows.hidden = !plan.steps.length;
    note.textContent = token ? 'Исполнители запустятся по одному. Затем менеджер ' + result.manager +
      ' (Codex, только чтение' + reserve(result.reserve_microusd) + ') подготовит сводку. ' +
      'Возможны расходы на модели. Приёмка останется за вами.' : '';
    confirm.hidden = !token;
    reload.hidden = !!token;
  }

  async function send(start) {
    if (busy || !target || (start && !token)) return;
    if (!current(target.project, target.id)) { dialog.close(); return; }
    const t = target;
    busy = true;
    form.setAttribute('aria-busy', 'true');
    error.hidden = true;
    confirm.disabled = reload.disabled = close.disabled = true;
    try {
      const result = await postJson(url(t), start ? { action:'start', token } : { action:'preview' });
      if (!current(t.project, t.id)) { dialog.close(); return; }
      if (!start && result?.plan?.parent === t.id) {
        render(result);
      } else if (start && result?.run_id) {
        if (state.manager?.parent === t.id) {
          state.manager.run = result;
          refreshFamily(state.byId.get(t.id));
        }
        dialog.close();
        await refreshTasks();
        schedule(0);
      } else {
        throw Object.assign(new Error(), {network:true});
      }
    } catch (e) {
      token = null;
      error.hidden = reload.hidden = false;
      confirm.hidden = true;
      summary.textContent = note.textContent = '';
      accessNote.hidden = rows.hidden = true;
      error.textContent = e.network ? (start ? 'Проверьте состояние запуска в карточке перед повтором.' :
        'Не удалось получить назначения. Проверьте соединение.') : e.message;
      if (start) schedule(0);
    } finally {
      busy = false;
      form.removeAttribute('aria-busy');
      confirm.disabled = reload.disabled = close.disabled = false;
      if (dialog.open) (reload.hidden ? close : reload).focus({preventScroll:true});
    }
  }

  function open(task) {
    target = { project:state.project, id:task.id };
    token = null;
    $('manager-destination').textContent = target.project + ' · #' + task.id + ' ' + task.subject;
    summary.textContent = 'Проверяем назначения…';
    note.textContent = '';
    accessNote.hidden = rows.hidden = confirm.hidden = error.hidden = reload.hidden = true;
    dialog.showModal();
    send(false);
  }
  form.onsubmit = e => { e.preventDefault(); send(true); };
  reload.onclick = () => send(false);
  close.onclick = () => dialog.close();
  dialog.oncancel = e => { if (busy) e.preventDefault(); };
  dialog.onclose = () => {
    if (dialog.open) return;
    if (target && current(target.project, target.id)) $('manager-action')?.focus({preventScroll:true});
    rows.replaceChildren();
    target = token = null;
  };
  return { active, forTask, detail, panel };
};
