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
  function reset() {
    generation++;
    previous = '';
    queue.replaceChildren();
    people.replaceChildren();
    note.textContent = '';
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
          t.status === 'in_progress' ? 'В работе' : statusLabel(t),
          t.verified ? 'С проверкой тестировщиком' : '',
          t.attempt ? 'Попытка ' + t.attempt : '',
        ]
          .filter(Boolean)
          .join(' · '),
      }),
      h('div', { class: 'hit-head' }, title, contextButton(t.id)),
      h('div', { class: 'team-reason ' + tone, text: reason }),
      t.last_note ? h('div', { class: 'hit-quote', text: t.last_note }) : null,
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

  function publish(t) {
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
        expired: 'Истёк срок работы',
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
      h('strong', { text: label(latest) }),
      latest.state === 'working'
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
  return { refresh, reset, publish, history };
};
