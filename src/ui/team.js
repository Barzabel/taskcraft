'use strict';
window.TaskCraftTeam = function ({
  $,
  h,
  state,
  getJson,
  postJson,
  openDrawer,
  refreshTasks,
  statusLabel,
  fmtDateTime,
  knowledge,
  openTeam,
}) {
  const { types, contextButton } = knowledge;
  const roles = {
    leader: 'Руководитель',
    manager: 'Менеджер',
    analyst: 'Аналитик',
    designer: 'Дизайнер',
    developer: 'Разработчик',
    tester: 'Тестировщик',
    agent: 'Агент',
  };
  const names = { active: 'На связи', draining: 'Завершает работу', expired: 'Нет связи' };
  const queue = $('team-queue'),
    people = $('team-agents'),
    note = $('team-note');
  let generation = 0,
    previous = '';
  const empty = (text) => h('p', { class: 'team-empty', text });
  const stats = $('stats'), body = $('stats-content'), update = $('stats-status');
  let request = 0;
  function reset() {
    generation++;
    request++;
    if (stats.open) stats.close();
    previous = '';
    queue.replaceChildren();
    people.replaceChildren();
    note.textContent = '';
  }
  function evidence(snapshot, caption = 'Git') {
    if (!snapshot) return null;
    const build = snapshot.build_at || (!('dirty' in snapshot) && snapshot.at);
    const state = snapshot.dirty ? 'есть изменения' : build ? 'сборка ' + fmtDateTime(build) : 'без записи о сборке';
    return h(
      'details', { class: 'team-evidence' },
      h('summary', { text: caption + ' ' + snapshot.revision.slice(0, 12) + ' · ' + state }),
      h('code', { text: snapshot.revision }),
      build ? null : h('div', { class: 'hit-meta', text: 'Снимок от ' + fmtDateTime(snapshot.at) }),
      snapshot.artifacts.map((file) => [
        h('div', { text: file.file + ' · ' + file.bytes.toLocaleString('ru') + ' байт' }),
        h('code', { text: 'SHA-256 ' + file.sha256 }),
      ]),
      (snapshot.missing || []).map((name) => h('div', { class: 'team-issue', text: 'Файл отсутствует · ' + name })),
    );
  }
  const time = (s) => {
    const hours = Math.floor(s / 3600), minutes = Math.floor(s % 3600 / 60);
    return hours ? hours + ' ч ' + minutes + ' мин' : minutes ? minutes + ' мин ' + s % 60 + ' с' : s + ' с';
  };
  const percent = (v) => v == null ? '—' : v.toLocaleString('ru') + ' %';
  const amount = (row) => row.cost_microusd == null ? 'Нет данных' :
    (row.cost_microusd / 1e6).toLocaleString('ru', { maximumFractionDigits: 6 }) + ' $';
  const hint = (text) => h('p', { class: 'metric-hint', text });
  const tokens = (n) => n == null ? '—' : n.toLocaleString('ru');
  function coverage(row) {
    return 'Вызовы с ценой ' + row.priced_calls + ' из ' + row.calls + ' · с токенами ' + row.token_calls +
      ' из ' + row.calls + ' · попытки без учёта вызовов ' + row.unmetered_attempts;
  }
  function statsRow(row) {
    const value = (name, value) => h('span', {}, h('small', { text: name }), value);
    return h(
      'details', { class: 'metric-row' },
      h('summary', {}, h('b', { text: row.agent }),
        value('Занятость', time(row.busy_seconds)),
        value('Завершено', row.completed + ' из ' + row.attempts),
        value('Успех этапов', percent(row.success_percent)),
        value('Учтено', amount(row))),
      hint('В работе ' + row.active + ' · передано ' + row.handoffs + ' · возвращено в очередь ' + row.released +
        ' · истёк срок ' + row.expired + ' · продолжено ' + row.resumed),
      hint('Проверено своих версий ' + row.reviewed + ' · прошли ' + row.accepted +
        ' (' + percent(row.acceptance_percent) + ') · чужих проверено ' + (row.passed + row.failed) +
        ' · отправлено на доработку ' + row.failed),
      hint('Входные токены ' + tokens(row.input_tokens) + ' · выходные ' + tokens(row.output_tokens) +
        ' · неуспешные вызовы ' + row.failed_calls),
      hint(coverage(row)),
    );
  }
  async function loadStats() {
    const stamp = ++request;
    const project = state.project;
    update.textContent = 'Считаем показатели…';
    $('stats-reload').disabled = true;
    try {
      const data = await getJson('/api/team?project=' + encodeURIComponent(project) + '&stats=1');
      if (stamp !== request || !stats.open || project !== state.project) return;
      const row = data.totals;
      const metric = (name, value, note) =>
        h('div', {}, h('span', { text: name }), h('strong', { text: value }), h('small', { text: note }));
      const expanded = [...body.querySelectorAll('.metric-row[open] b')].map((n) => n.textContent);
      body.replaceChildren(
        h('div', { class: 'metric-strip' },
          metric('Занятость', time(row.busy_seconds), time(row.effort_seconds) + ' в сумме'),
          metric('Завершено', row.completed, 'Попыток ' + row.attempts + ' · передач ' + row.handoffs),
          metric('Прошли проверку', percent(row.acceptance_percent), row.accepted + ' из ' + row.reviewed + ' версий'),
          metric('Учтено расходов', amount(row), 'С ценой ' + row.priced_calls + ' из ' + row.calls + ' вызовов')),
        h('h3', { text: 'Исполнители' }),
        ...(data.agents.length ? data.agents.map(statsRow) : [empty('Ещё нет попыток. Здесь появятся и отключившиеся исполнители.')]),
        hint('Успех этапов учитывает завершения и передачи. Возвраты, истёкшие сроки и проваленные проверки снижают долю. Активные и продолженные попытки исключены.'),
        hint('Занятость исключает пересечения по времени. Сумма включает параллельную работу.' +
          (row.missing_time ? ' Без точного времени ' + row.missing_time + '.' : '')),
        h('h3', { text: 'Расходы и токены' }),
        hint('Входные токены ' + tokens(row.input_tokens) + ' · выходные ' + tokens(row.output_tokens) +
          ' · неуспешные вызовы ' + row.failed_calls),
        hint(coverage(row) + '. В сумме только известные цены.'),
        h('h3', { text: 'Последние сборки' }),
        ...(data.builds.length ? data.builds.slice().reverse().map((b) => evidence(b)) :
          [hint('Сборок пока нет. Команда project build сохраняет версию Git и контрольные суммы файлов.')]),
      );
      body.querySelectorAll('.metric-row').forEach((item) => {
        item.open = expanded.includes(item.querySelector('b').textContent);
      });
      update.textContent = project + ' · за всё время до ' + fmtDateTime(data.as_of);
    } catch (e) {
      if (stamp === request) update.textContent = 'Не удалось прочитать статистику. ' + e.message;
    } finally {
      if (stamp === request) $('stats-reload').disabled = false;
    }
  }
  $('team-stats').onclick = () => {
    body.replaceChildren();
    stats.showModal();
    loadStats();
  };
  $('stats-reload').onclick = loadStats;
  $('stats-close').onclick = () => stats.close();
  function restart(t) {
    if (t.status !== 'in_progress' || !t.claimed_by || !t.attempt) return null;
    const quote = (s) => "'" + s.replaceAll("'", "''") + "'";
    const preview = 'taskcraft-cli agent resume ' + quote(state.project) + ' --agent ' + quote(t.claimed_by) + ' --id ' + t.id;
    return h('details', { class: 'team-restart' },
      h('summary', { text: 'Продолжить после перезапуска' }),
      hint('На компьютере исполнителя проверьте последнюю заметку и версию проекта.'),
      h('code', { text: preview }),
      hint('Если прежний процесс остановлен и can_resume установлен в true, начните новую попытку с сохранённым контекстом.'),
      h('code', { text: preview + ' --apply --attempt ' + t.attempt }));
  }
  function person(a) {
    return h(
      'div',
      { class: 'find-entry' },
      h(
        'div',
        { class: 'team-person' },
        h('strong', { text: a.agent }),
        h('small', { class: a.state === 'active' ? 'team-live' : 'team-issue', text: names[a.state] }),
      ),
      h('div', { class: 'team-reason', text: a.roles.map((r) => roles[r] || r).join(', ') }),
      a.capabilities.length ? h('div', { class: 'hit-meta', text: a.capabilities.join(' · ') }) : null,
      h('div', { class: 'hit-meta', text: 'Последняя связь ' + fmtDateTime(a.last_seen_at) }),
    );
  }
  function task(t) {
    const title = h('button', {
      type: 'button',
      class: 'hit-title',
      text: t.subject,
      'data-team-id': t.id,
    });
    title.onclick = async () => {
      const project = state.project;
      if (!state.byId.has(t.id)) await refreshTasks();
      if (project !== state.project || state.view !== 'team') return;
      if (!state.byId.has(t.id)) {
        note.textContent = 'Задача больше недоступна.';
        return;
      }
      openDrawer(t.id, title);
    };
    const available = t.available.join(', ');
    const reason = {
      working: 'В работе у ' + t.claimed_by + ' до ' + fmtDateTime(t.lease_until),
      disconnected:
        'Сессия ' +
        t.claimed_by +
        ' недоступна. Задачу можно будет забрать после ' +
        fmtDateTime(t.lease_until),
      dependencies: 'Ждёт ' + t.blockers.map((id) => '#' + id).join(', '),
      unstaffed: t.owner
        ? 'Назначен ' + t.owner + ' · нет доступного исполнителя'
        : 'Нет активного агента для этой работы',
      manual: 'Вне очереди агентов' + (t.owner ? ' · ' + t.owner : ''),
      blocked: 'Заблокирована вручную',
      human: 'Нужен человек для приёмки',
      expired: 'Срок работы ' + t.claimed_by + ' истёк' + (available ? ' · могут забрать: ' + available : ''),
      ready: 'Могут забрать: ' + available,
    }[t.reason];
    const tone = ['working', 'ready'].includes(t.reason)
      ? 'team-live'
      : t.reason === 'manual'
        ? ''
        : 'team-issue';
    return h(
      'article',
      { class: 'find-entry' },
      h('div', {
        class: 'hit-meta',
        text: [
          '#' + t.id,
          types[t.work_type],
          t.status === 'in_progress' ? (t.recovery ? 'Работа прервана' : 'В работе') : statusLabel(t),
          t.verified ? 'С проверкой тестировщиком' : '',
          t.attempt ? 'Попытка ' + t.attempt : '',
        ]
          .filter(Boolean)
          .join(' · '),
      }),
      h('div', { class: 'hit-head' }, title, contextButton(t.id)),
      h('div', { class: 'team-reason ' + tone, text: reason }),
      t.last_note ? h('div', { class: 'hit-quote', text: t.last_note }) : null,
      restart(t),
    );
  }
  async function refresh() {
    const current = ++generation;
    if (!previous) note.textContent = 'Загружаем очередь…';
    try {
      const data = await getJson('/api/team?project=' + encodeURIComponent(state.project));
      if (current !== generation || state.view !== 'team' || data.project !== state.project) return;
      const count = (reason) => data.queue.filter((t) => t.reason === reason).length;
      const groups = {
        ready: 'Можно взять',
        working: 'В работе',
        unstaffed: 'Нет исполнителя',
        dependencies: 'Ждут зависимостей',
        disconnected: 'Нет связи',
        expired: 'Истёк срок',
        blocked: 'Заблокированы',
        manual: 'Вручную',
        human: 'Ждут человека',
      };
      note.textContent = Object.entries(groups)
        .filter(([reason]) => count(reason) > 0)
        .map(([reason, label]) => label + ': ' + count(reason))
        .join(' · ');
      const snapshot = JSON.stringify(data);
      if (previous === snapshot) return;
      previous = snapshot;
      const focused = document.activeElement?.dataset.teamId;
      people.replaceChildren(
        ...(data.agents.length
          ? data.agents.map(person)
          : [
              empty(
                'Пока нет зарегистрированных агентов. Подключите исполнителя через agent_register или CLI.',
              ),
            ]),
      );
      queue.replaceChildren(
        ...(data.queue.length
          ? data.queue.map(task)
          : [empty('Очередь пуста. Поставьте задачу из бэклога или создайте новую.')]),
      );
      if (focused) queue.querySelector('[data-team-id="' + focused + '"]')?.focus({ preventScroll: true });
    } catch (e) {
      if (current === generation) note.textContent = 'Не удалось обновить очередь. ' + e.message;
    }
  }

  function recoverTask(t, project, recovery) {
    const owner = h('select', { class: 'input', disabled: true });
    const hint = h('p', { role: 'status' });
    const error = h('p', { role: 'alert', hidden: true });
    const send = h('button', {
      type: 'submit',
      class: 'btn btn-primary',
      text: 'Подтвердить возврат',
      disabled: true,
    });
    const form = h(
      'form',
      {},
      h('p', { text: 'Этап «' + types[t.work_type] + '», заметки и источники сохранятся.' }),
      h('label', {}, 'Следующий исполнитель', owner),
      hint,
      send,
      error,
    );
    const details = h(
      'details',
      { class: 'team-publish team-recovery' },
      h('summary', { text: 'Вернуть в очередь' }),
      form,
    );
    const live = () => details.isConnected && state.project === project;
    let loading = 0,
      saving = false;
    async function loadCandidates() {
      const seq = ++loading;
      if (!details.open || saving) return;
      send.disabled = owner.disabled = true;
      owner.replaceChildren();
      hint.textContent = 'Проверяем доступных исполнителей…';
      try {
        const data = await getJson('/api/team?project=' + encodeURIComponent(project));
        if (!live() || seq !== loading) return;
        const current = data.queue.find((row) => row.id === t.id);
        const now = current?.recovery;
        if (
          !now ||
          now.attempt !== recovery.attempt ||
          now.agent !== recovery.agent ||
          now.lease_until !== recovery.lease_until ||
          current.owner !== t.owner
        ) {
          hint.textContent = 'Назначение уже изменилось. Обновляем задачу…';
          await refreshTasks();
          return;
        }
        const names = current.recovery_candidates;
        owner.replaceChildren(
          h('option', { value: '', text: 'Без назначения' }),
          ...names.map((name) => h('option', { value: name, text: name })),
        );
        owner.value = names.includes(t.owner) ? t.owner : '';
        const describe = () => {
          hint.textContent = owner.value
            ? 'Задача будет ждать, пока её возьмёт ' + owner.value + '.'
            : (t.owner ? 'Назначение на ' + t.owner + ' будет снято. ' : '') +
              (names.length
                ? 'Задачу сможет взять любой агент нужной роли.'
                : 'Сейчас нет подходящих агентов. Задача останется в очереди до их подключения.');
        };
        owner.onchange = () => {
          error.hidden = true;
          describe();
        };
        describe();
        send.disabled = owner.disabled = false;
      } catch (_) {
        if (!live() || seq !== loading) return;
        hint.textContent = 'Не удалось проверить очередь. Закройте и снова раскройте форму.';
      }
    }
    details.ontoggle = () => {
      error.hidden = true;
      loadCandidates();
    };
    form.onsubmit = async (e) => {
      e.preventDefault();
      if (!live() || send.disabled || saving) return;
      saving = send.disabled = owner.disabled = true;
      error.hidden = true;
      try {
        await postJson('/api/tasks/' + t.id + '/queue?project=' + encodeURIComponent(project), {
          previous_status: t.status,
          previous_type: t.work_type,
          previous_owner: t.owner,
          work_type: t.work_type,
          owner: owner.value || null,
          recover: recovery,
        });
        if (state.project === project) {
          hint.textContent = 'Задача возвращена в очередь.';
          await refreshTasks();
        }
      } catch (err) {
        if (!live()) return;
        error.hidden = false;
        error.textContent = err.network
          ? 'Нет связи с TaskCraft. Проверьте состояние задачи.'
          : err.status === 409
            ? err.message
            : 'Не удалось вернуть задачу в очередь. Проверьте состояние задачи и повторите попытку.';
        saving = send.disabled = owner.disabled = false;
        if (err.status === 409) {
          await refreshTasks();
          if (live()) await loadCandidates();
        }
        if (live() && details.open) (owner.disabled ? details.querySelector('summary') : owner).focus();
      }
    };
    return details;
  }

  function publish(t) {
    if (t.activity?.recovery) return recoverTask(t, state.project, t.activity.recovery);
    if (
      t.workflow ||
      t.claimed_by ||
      !['backlog', 'refinement', 'pending'].includes(t.status) ||
      t.work_type === 'acceptance'
    )
      return null;
    const project = state.project;
    const select = h(
      'select',
      { class: 'input' },
      Object.entries(types)
        .filter(([k]) => k !== 'acceptance')
        .map(([value, text]) => h('option', { value, text })),
    );
    select.value = t.work_type;
    const owner = h('input', {
      class: 'input',
      placeholder: 'Любой агент подходящей роли',
      value: t.owner || '',
      list: 'team-directory',
    });
    const directory = h('datalist', { id: 'team-directory' });
    const send = h('button', {
      type: 'submit',
      class: 'btn btn-primary',
      text: t.status === 'pending' ? 'Сохранить назначение' : 'Поставить в очередь',
    });
    const error = h('p', { role: 'alert', hidden: true });
    const form = h(
      'form',
      {},
      h('label', {}, 'Тип работы', select),
      h('label', {}, 'Исполнитель', owner),
      directory,
      h('p', {
        text: 'Оставьте исполнителя пустым, чтобы задачу мог взять любой агент нужной роли. Запуск агента выполняется отдельно.',
      }),
      send,
      error,
    );
    const details = h(
      'details',
      { class: 'team-publish' },
      h('summary', { text: t.status === 'pending' ? 'Назначение в очереди' : 'В очередь команды' }),
      form,
    );
    details.ontoggle = async () => {
      if (!details.open || directory.children.length) return;
      try {
        const data = await getJson('/api/team?project=' + encodeURIComponent(project));
        directory.replaceChildren(
          ...data.agents.map((a) =>
            h('option', { value: a.agent, label: a.roles.map((r) => roles[r] || r).join(', ') }),
          ),
        );
      } catch (_) {
        /* Optional directory. The store always checks the submitted owner. */
      }
    };
    form.onsubmit = async (e) => {
      e.preventDefault();
      send.disabled = true;
      error.hidden = true;
      try {
        await postJson('/api/tasks/' + t.id + '/queue?project=' + encodeURIComponent(project), {
          previous_status: t.status,
          previous_type: t.work_type,
          previous_owner: t.owner,
          work_type: select.value,
          owner: owner.value.trim() || null,
        });
        if (state.project === project) {
          details.open = false;
          await refreshTasks();
        }
      } catch (err) {
        error.textContent = err.network
          ? 'Нет связи с TaskCraft. Проверьте состояние задачи.'
          : err.message.includes('owner')
            ? 'Выберите зарегистрированного агента подходящей роли или очистите поле исполнителя.'
            : err.message;
        error.hidden = false;
      } finally {
        send.disabled = false;
      }
    };
    return details;
  }

  function history(t) {
    const latest = t.activity?.latest;
    if (!latest) return null;
    const project = state.project;
    const label = (item) =>
      ({
        working: 'В работе',
        completed: 'Завершено',
        handoff: 'Передано на этап «' + types[item.to] + '»',
        released: 'Возврат в очередь',
        requeued: 'Возвращено в очередь после истечения срока',
        expired: 'Истёк срок работы',
        resumed: 'Продолжено в новой попытке',
      })[item.state];
    const content = h('div', { class: 'team-attempts' });
    const details = h(
      'details',
      { class: 'team-history', 'data-task': t.id },
      h('summary', { text: 'История команды · ' + latest.attempt }),
      content,
    );
    const header = h(
      'div',
      { class: 'team-headline' },
      h('strong', { text: t.workflow ? 'До проверки · ' + label(latest) : label(latest) }),
      latest.state === 'working' || t.activity.recovery
        ? h('span', { class: 'hit-meta', text: latest.agent + ' · до ' + fmtDateTime(t.lease_until) })
        : null,
    );
    const note = t.activity.last_note
      ? h('div', { class: 'hit-quote team-latest', text: t.activity.last_note })
      : null;
    const box = h('section', { class: 'team-record', 'aria-label': 'Работа команды' }, header, note, details);
    let loading = false,
      loaded = false;
    details.ontoggle = async () => {
      if (!details.open || loading || loaded) return;
      loading = true;
      content.textContent = 'Загружаем историю…';
      try {
        const data = await getJson('/api/team?project=' + encodeURIComponent(project) + '&id=' + t.id);
        if (!box.isConnected || project !== state.project) return;
        content.replaceChildren(
          ...data.attempts.map((item) => {
            const notes = item.notes.map((text, index) => {
              const last = index === item.notes.length - 1;
              const prefix =
                last && item.state === 'handoff'
                  ? 'Передача'
                  : last && item.state === 'released'
                    ? 'Причина возврата'
                    : 'Заметка';
              return h(
                'div',
                { class: 'team-entry' },
                h('span', { class: 'hit-origin', text: prefix }),
                text,
              );
            });
            return h(
              'article',
              { class: 'team-attempt' },
              h('strong', { text: '№' + item.attempt + ' · ' + item.agent + ' · ' + types[item.work_type] }),
              h('div', {
                class: 'hit-meta',
                text: label(item) + ' · ' + fmtDateTime(item.ended_at || item.started_at),
              }),
              notes.reverse(),
              evidence(item.evidence),
              evidence(item.start, 'В начале'),
            );
          }),
        );
        loaded = true;
      } catch (_) {
        content.textContent = 'Не удалось прочитать историю. Откройте её ещё раз.';
      } finally {
        loading = false;
      }
    };
    return box;
  }
  $('team-nav').onclick = () => {
    openTeam();
    refresh();
  };
  return { refresh, reset, publish, history, evidence };
};
