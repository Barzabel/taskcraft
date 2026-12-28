// Launch controls are specific to the parent named by the local operator.
// Browser choices are limited to offered roles and steps in the preview.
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
    waiting_dependencies: 'Ждёт выполнения', upstream_failed: 'Нет успешной сдачи',
    expired: 'Срок запуска истёк', policy_changed: 'Изменились настройки менеджера',
    unavailable: 'Проверьте условия задачи, зависимости и бюджет', blocked: 'Заблокировано', failed: 'Ошибка',
    needs_review: 'Проверьте историю', cancelled: 'Остановлено', not_started: 'Не запускалось',
  };
  const roles = { developer: 'Разработчик', analyst: 'Аналитик', designer: 'Дизайнер', tester: 'Тестировщик' };
  const issues = ['unavailable', 'failed', 'blocked', 'needs_review', 'upstream_failed', 'expired', 'policy_changed'];
  const roleNames = { development:roles.developer, analysis:roles.analyst, design:roles.designer, testing:roles.tester };
  const ids = list => list.map(id => '#' + id).join(', ');
  const active = () => ['starting', 'running', 'summarizing', 'stopping'].includes(state.manager?.run?.phase);
  const forTask = task => state.manager?.parent === task.id ? state.manager : null;
  const url = t => '/api/tasks/' + t.id + '/manager?project=' + encodeURIComponent(t.project);
  const reserve = n => n ? ' · резерв ' + (n / 1e6).toLocaleString('ru-RU', { maximumFractionDigits:6 }) + ' $' : '';
  let target, token, busy = false;
  const choices = new Map(), deferred = new Set();

  function detail(parent, id) {
    const row = forTask(parent)?.run?.steps.find(s => s.id === id);
    if (!row) return null;
    const skipped = row.reason && 'При запуске пропущена · ' + row.reason;
    const waits = ['waiting_dependencies', 'upstream_failed'].includes(row.state) && row.after?.length;
    return h('span', { class: 'family-detail' + (issues.includes(row.state) ? ' manager-issue' : ''),
      text: skipped || row.profile + ' · ' + (labels[row.state] || row.state) + (waits ? ' · ' + ids(row.after) : '') });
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
    const history = !run && info.previous?.map(row =>
      '#' + row.id + ' · ' + (labels[row.state] || 'Проверьте историю')).join(', ');
    return h('div', { class:'manager-panel' },
      h('div', { class:'family-summary' }, h('span', { role:'status', text }), button),
      history ? h('p', { text:'Журнал прошлого запуска — ' + history +
        '. Продолжение требует нового подтверждения.' }) : null,
      run?.summary ? h('p', { id:'manager-report', text:run.summary }) : null, warning);
  }

  function roleSelect(step) {
    if (!step.role_options?.length) return null;
    const select = h('select', { id:'manager-role-' + step.id, class:'input',
      'aria-label':'Роль на один запуск для #' + step.id },
      h('option', { value:'', text:'Не назначать' }),
      step.role_options.map(key => h('option', { value:key, text:roleNames[key] })));
    select.value = step.chosen_role || '';
    select.onchange = () => {
      if (select.value) choices.set(step.id, select.value);
      else choices.delete(step.id);
      send(false, select.id);
    };
    return h('label', { class:'manager-role' }, 'Роль на этот запуск', select);
  }

  function render(result) {
    const { plan, profiles } = result;
    token = result.token;
    deferred.clear();
    const ready = plan.steps.filter(s => s.profile);
    const later = plan.steps.filter(s => s.later);
    const skipped = plan.steps.filter(s => !s.profile && !s.later);
    const checks = new Map();
    const readyIds = new Set(ready.map(s => s.id));
    const permitted = s => s.after.every(id => readyIds.has(id) || deferred.has(id));
    const seconds = result.chain_timeout_secs;
    const limit = seconds % 60 === 0 ? seconds / 60 + ' мин' : seconds + ' с';
    $('manager-destination').textContent = target.project + ' · #' + plan.parent + ' ' + plan.subject;

    function update() {
      // Removing an intermediate step also removes its dependent selections.
      // Never check anything on the user's behalf.
      let count;
      do {
        count = deferred.size;
        for (const step of later) if (!permitted(step)) deferred.delete(step.id);
      } while (deferred.size !== count);
      for (const step of later) {
        const checkbox = checks.get(step.id);
        checkbox.disabled = !token || !permitted(step);
        checkbox.checked = deferred.has(step.id);
        checkbox.closest('li').toggleAttribute('data-skip', !checkbox.checked);
      }
      const assigned = ready.map(s => profiles[s.profile]);
      for (const step of later) if (deferred.has(step.id)) assigned.push(profiles[step.later]);
      summary.textContent = plan.blocked || (assigned.length
        ? 'Сейчас — ' + ready.length + (later.length ? ' · после выполнения — ' + deferred.size + ' из ' + later.length : '') +
          (skipped.length ? ' · пропуски — ' + skipped.length : '')
        : 'Нет доступных подзадач. Проверьте тип работы и очередь.');
      const risks = [];
      if (assigned.some(p => p.sandbox === 'workspace-write')) risks.push('Разрешена запись в рабочую папку.');
      if (assigned.some(p => !p.sandbox)) risks.push('Проверьте разрешения Qwen в режиме auto.');
      accessNote.hidden = !risks.length || !token;
      accessNote.textContent = risks.join(' ');
      note.textContent = token ? (deferred.size ? 'На старт всех шагов — ' + limit + ' с подтверждения. ' : '') +
        'Исполнители запустятся по одному. Затем менеджер ' + result.manager +
        ' (Codex, только чтение' + reserve(result.reserve_microusd) + ') подготовит сводку. ' +
        'Возможны расходы на модели. Приёмка останется за вами.' : '';
    }

    function group(title, steps) {
      return steps.map((step, index) => {
        const profile = step.profile || step.later;
        const p = profile && profiles[profile];
        const access = !p ? null : p.sandbox === 'read-only' ? 'Только чтение' :
          p.sandbox === 'workspace-write' ? 'Разрешена запись в рабочую папку' : 'Qwen в режиме auto';
        const name = p && (p.agent_id === profile ? profile : p.agent_id + ' (' + profile + ')');
        let choice;
        if (step.later) {
          const label = 'Запустить после ' + ids(step.after);
          const input = h('input', { type:'checkbox', 'data-after':step.id,
            'aria-label':label + ' · #' + step.id + ' ' + step.subject });
          checks.set(step.id, input);
          input.onchange = () => {
            if (input.checked) deferred.add(step.id);
            else deferred.delete(step.id);
            update();
          };
          choice = h('label', { class:'form-check' }, input, label);
        }
        return h('li', { 'data-skip': !step.profile },
          !index ? h('h3', { text:title }) : null,
          h('span', { class:'line-id', text:'#' + step.id }),
          h('div', {}, h('strong', { text:step.subject }),
            h('p', { text:p ? roles[p.role] + ' · ' + name + ' · ' + p.client : step.reason }),
            p ? h('p', { class:p.sandbox === 'read-only' ? '' : 'manager-access',
              text:access + (p.verification ? ' · с проверкой' : '') +
                (p.handoff_to ? ' · далее ' + (workTypes[p.handoff_to] || p.handoff_to) : '') +
                reserve(p.reserve_microusd) }) : null, choice, roleSelect(step)));
      });
    }
    rows.replaceChildren(...group('Сейчас', ready), ...group('После выполнения', later), ...group('Пропуски', skipped));
    rows.scrollTop = 0;
    rows.hidden = !plan.steps.length;
    confirm.hidden = !token;
    reload.hidden = !!token;
    update();
  }

  async function send(start, focusId) {
    if (busy || !target || (start && !token)) return;
    if (!current(target.project, target.id)) { dialog.close(); return; }
    const t = target;
    busy = true;
    form.setAttribute('aria-busy', 'true');
    error.hidden = true;
    confirm.disabled = reload.disabled = close.disabled = true;
    rows.inert = true;
    try {
      const body = start ? { action:'start', token, deferred:[...deferred] } :
        { action:'preview', roles:Array.from(choices, ([id, work_type]) => ({id, work_type})) };
      const result = await postJson(url(t), body);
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
      choices.clear();
      deferred.clear();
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
      rows.inert = false;
      confirm.disabled = reload.disabled = close.disabled = false;
      if (dialog.open) {
        const role = focusId && !rows.hidden && $(focusId);
        if (role) role.focus();
        else (reload.hidden ? close : reload).focus({preventScroll:true});
      }
    }
  }

  function open(task) {
    target = { project:state.project, id:task.id };
    choices.clear();
    deferred.clear();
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
