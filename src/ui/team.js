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
  const names = { active: 'Регистрация действует', draining: 'Регистрация действует · без новых задач', expired: 'Регистрация истекла' };
  const bindings = {
    current: 'Текущая сессия',
    replaced: 'Прежняя сессия',
    expired: 'Регистрация истекла',
    missing: 'Нет регистрации',
    unbound: 'Без привязки к сессии',
  };
  const binding = (t) => bindings[t.session_binding] || 'Сессия неизвестна';
  const expired = (t) => t.lease_expired ?? (t.reason === 'expired');
  const reasons = {
    wait_external: 'Ожидание внешнего сервиса', wait_answer: 'Ожидание ответа',
    wait_resource: 'Ожидание ресурса', wait_review: 'Ожидание проверки',
    ready: 'В очереди', claimed: 'У исполнителя', expired: 'Срок захвата истёк',
    question: 'Открыт вопрос', material: 'Материал на согласовании', dependency: 'Зависимости',
    blocked: 'Заблокирована', review: 'На проверке', testing: 'Тестирование',
    backlog: 'Бэклог', refinement: 'Уточнение', in_progress: 'В работе без захвата',
    idle: 'Нет открытой работы', unknown: 'Нет данных',
  };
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
  const count = (n) => n == null ? '—' : n.toLocaleString('ru');
  function requests(row, observed = false) {
    function value(key) {
      // The timeline only supplies a count when every observed launch reported it.
      if (observed || row[key] == null || row.fully_reported?.[key] != null) return count(row[key]);
      const known = row['calls_with_' + key];
      const scope = known < row.calls ? ', учтено запусков ' + count(known) + ' из ' + count(row.calls) : '';
      return count(row[key]) + ' (частично' + scope + ')';
    }
    const parts = row.provider_requests == null ? ['Запросы к провайдеру — нет данных'] :
      ['Запросы к провайдеру ' + value('provider_requests'), 'из них у классификатора ' + value('classifier_requests')];
    if (row.unmetered_attempts) parts.push('попыток без учёта ' + count(row.unmetered_attempts));
    if (row.pending_calls) parts.push('ожидают результата ' + count(row.pending_calls));
    return parts.join(' · ');
  }
  function coverage(row) {
    return 'Запуски с ценой ' + row.priced_calls + ' из ' + row.calls + ' · с токенами ' + row.token_calls +
      ' из ' + row.calls;
  }
  function statsRow(row) {
    const value = (name, value) => h('span', {}, h('small', { text: name }), value);
    return h(
      'details', { class: 'metric-row' },
      h('summary', {}, h('b', { text: row.agent }),
        value('Время попыток', time(row.busy_seconds)),
        value('Завершено', row.completed + ' из ' + row.attempts),
        value('Успех этапов', percent(row.success_percent)),
        value('Учтено', amount(row))),
      hint('В работе ' + row.active + ' · передано ' + row.handoffs + ' · возвращено в очередь ' + row.released +
        ' · истёк срок ' + row.expired + ' · продолжено ' + row.resumed),
      hint('Проверено своих версий ' + row.reviewed + ' · прошли ' + row.accepted +
        ' (' + percent(row.acceptance_percent) + ') · чужих проверено ' + (row.passed + row.failed) +
        ' · отправлено на доработку ' + row.failed),
      hint('Входные токены ' + count(row.input_tokens) + ' · выходные ' + count(row.output_tokens) +
        ' · неуспешные запуски ' + row.failed_calls),
      hint(requests(row)),
      hint(coverage(row)),
    );
  }
  function intervals(report, navigation) {
    const totals = report.totals;
    if (!totals.attempts) return [hint('Для этой выборки нет попыток.')];
    const labels = {
      active: 'В работе', completed: 'Завершено', passed: 'Проверено', failed: 'На доработку',
      handoff: 'Передано', resumed: 'Возобновлено', released: 'Возвращено', expired: 'Срок истёк',
    };
    const rows = report.entries.map((entry) => {
      const start = Date.parse(entry.started_at), end = Date.parse(entry.until);
      return { entry, start, end, known: Number.isFinite(start) && Number.isFinite(end) && start <= end };
    });
    const valid = rows.filter((r) => r.known);
    const first = Math.min(...valid.map((r) => r.start)), last = Math.max(...valid.map((r) => r.end));
    const sameDay = valid.length && new Date(first).toDateString() === new Date(last).toDateString();
    const stamp = (ms) => {
      const d = new Date(ms);
      const full = fmtDateTime(ms) + ':' + String(d.getSeconds()).padStart(2, '0');
      return sameDay ? full.slice(-8) : full;
    };
    const summary = ['Попыток ' + totals.attempts];
    if (totals.span_seconds != null) {
      summary.push('прошло ' + time(totals.span_seconds), 'без захвата ' + time(totals.gap_seconds));
    }
    summary.push('полная стоимость ' + (totals.fully_reported.cost_microusd == null
      ? 'неизвестна' : amount(totals.fully_reported)));
    return [
      hint(summary.join(' · ')),
      totals.provider_requests == null ? null : hint(requests(totals)),
      rows.length < totals.attempts ? hint(
        (rows.length ? 'На шкале ' + (report.omitted + 1) + '–' + (report.omitted + rows.length) + ' из ' +
          totals.attempts + '.' : 'Более ранних попыток нет.') +
        (report.omitted ? ' Более ранних попыток ' + report.omitted + ', из них в работе ' + report.omitted_active + '.' : '')
      ) : null,
      navigation,
      valid.length ? hint((sameDay ? fmtDateTime(first).slice(0, 10) + ' · ' : '') +
        'Местное время. Общий масштаб для показанных интервалов. Ожидание внутри попытки включено.') : null,
      h('ol', { class: 'timeline-list' }, rows.map(({ entry, start, end, known }) => {
        const calls = entry.observed?.calls;
        const track = h('div', { class: 'timeline-track', 'aria-hidden': 'true' });
        if (known) {
          const bar = h('span');
          const span = Math.max(1, last - first);
          bar.style.left = 'min(' + (100 * (start - first) / span) + '%, calc(100% - 2px))';
          bar.style.width = (100 * (end - start) / span) + '%';
          track.append(bar);
        }
        return h('li', { 'data-outcome': entry.state },
          h('div', {}, h('b', { text: '#' + entry.id + ' · ' + entry.agent }),
            h('small', { text: (types[entry.work_type] || entry.work_type) + ' · попытка ' + entry.attempt })),
          h('div', { class: 'timeline-range' }, known ? stamp(start) + ' – ' + stamp(end) : 'Нет точного времени',
            known ? track : null,
            calls?.provider_requests == null ? null : h('small', { text: requests(calls, true) })),
          h('div', { class: 'timeline-end' }, labels[entry.state] || entry.state,
            h('small', { text: known ? time(Math.round((end - start) / 1000)) : '—' })));
      })),
    ];
  }
  function criticalPath(report) {
    const labels = { reported: 'Сообщил исполнитель', observed: 'По состоянию задачи', unknown: 'Нет наблюдений' };
    const stamp = (s) => fmtDateTime(s * 1000) + ':' + String(new Date(s * 1000).getSeconds()).padStart(2, '0');
    const list = h('ol', { class: 'timeline-list' });
    const more = h('button', { type: 'button', class: 'team-link', text: 'Ещё интервалы' });
    let start = 0;
    function append() {
      for (const item of report.path.slice(start, start + 100)) {
        const bar = h('span');
        bar.style.left = 'min(' + (100 * (item.from - report.from) / report.elapsed_seconds) + '%, calc(100% - 2px))';
        bar.style.width = (100 * item.seconds / report.elapsed_seconds) + '%';
        list.append(h('li', { 'data-source': item.source },
          h('div', {}, h('b', { text: item.chain.map((n) => '#' + n).join(' → ') || 'Пауза' }),
            h('small', { text: labels[item.source] })),
          h('div', { class: 'timeline-range' }, stamp(item.from) + ' – ' + stamp(item.to),
            h('div', { class: 'timeline-track', 'aria-hidden': 'true' }, bar)),
          h('div', { class: 'timeline-end' }, reasons[item.reason] || item.reason, h('small', { text: time(item.seconds) }))));
      }
      start += 100;
      more.hidden = start >= report.path.length;
    }
    more.onclick = append;
    append();
    const totals = Object.entries(report.by_reason).map(([name, s]) => (reasons[name] || name) + ' ' + time(s));
    return [
      hint('Всего ' + time(report.elapsed_seconds) +
        (report.unknown_seconds ? ' · наблюдалось ' + time(report.observed_seconds) +
          ' · нет данных за ' + time(report.unknown_seconds) : ' · все интервалы учтены')),
      !report.complete ? hint('История неполная. Для старых карточек наблюдения начинаются с первого сохранения после обновления.') : null,
      hint('Стрелка ведёт к задаче, которую ждали дольше всего. Захват включает паузы. Открытый вопрос сам по себе не доказывает простой.'),
      hint(totals.join(' · ') || 'Пока нет интервалов длительностью от секунды.'),
      list, more,
    ];
  }
  function timeline(previousTask, critical = false) {
    const project = state.project;
    const select = h('select', { class: 'input', 'aria-label': critical ? 'Конечная задача пути' : 'Задача на временной шкале' });
    const output = h('div', { 'aria-live': 'polite' });
    const panel = h('details', { class: critical ? 'metric-critical' : 'metric-timeline' },
      h('summary', { text: critical ? 'Критический путь и ожидания' : 'Временная шкала' }), select, output);
    let seq = 0;
    function pageButton(text, cursors) {
      const button = h('button', { type: 'button', class: 'btn btn-quiet', text });
      button.onclick = () => {
        select.focus({ preventScroll: true });
        load(cursors);
      };
      return button;
    }
    // Keep only page boundaries. Every response contains totals for the whole selection.
    async function load(cursors = []) {
      const n = ++seq;
      const live = () => n === seq && stats.open && panel.open && panel.isConnected && project === state.project;
      const filter = select.value ? '&id=' + encodeURIComponent(select.value) : '';
      const before = cursors.length ? '&before=' + encodeURIComponent(cursors.at(-1)) : '';
      output.replaceChildren(hint(critical ? 'Считаем интервалы…' : 'Загружаем попытки…'));
      try {
        const view = critical ? '&critical_path=1' : '&timeline=1';
        const data = await getJson('/api/team?project=' + encodeURIComponent(project) + view + filter + before);
        if (!live()) return;
        const navigation = data.next_before || before ? h('div', { class: 'team-headline metric-hint' },
          data.next_before && pageButton('Более ранние', [...cursors, data.next_before]),
          cursors.length > 1 && pageButton('Более поздние', cursors.slice(0, -1)),
          before && pageButton('К последним', [])) : null;
        output.replaceChildren(...(critical ? criticalPath(data) : intervals(data, navigation)).filter(Boolean));
      } catch (e) {
        if (!live()) return;
        if (before && e.status === 409) {
          output.replaceChildren(hint('История изменилась. Начните с последних попыток.'), pageButton('К последним', []));
        } else {
          output.replaceChildren(hint('Не удалось прочитать историю. ' + e.message), pageButton('Повторить', cursors));
        }
      }
    }
    panel.ontoggle = () => {
      if (!panel.open) return;
      if (!select.options.length) {
        select.append(h('option', { value: '', text: 'Все задачи' }));
        for (const task of state.byId.values()) {
          if (task.status !== 'deleted') select.append(h('option', { value: task.id,
            text: '#' + task.id + ' · ' + task.subject.slice(0, 100) }));
        }
        if (previousTask && state.byId.has(Number(previousTask))) select.value = previousTask;
      }
      load();
    };
    select.onchange = () => load();
    panel.open = previousTask !== undefined;
    return panel;
  }
  function budgetSummary(b) {
    const usd = (n) => amount({ cost_microusd: n });
    if (b.limit_microusd == null && !b.pending_calls && !b.unknown_calls) return [];
    return [
      h('h3', { text: 'Бюджет проекта' }),
      hint((b.limit_microusd == null ? 'Лимит не задан' : 'Лимит ' + usd(b.limit_microusd) +
        ' · доступно ' + usd(b.remaining_microusd)) + ' · в резерве ' + usd(b.reserved_microusd)),
      hint('Известные расходы с учётом удалённых задач ' + usd(b.priced_calls ? b.known_microusd : null) +
        ' · ждут результата ' + b.pending_calls + ' · без цены ' + b.unknown_calls),
      ...(b.blocked ? [h('p', { class: 'team-issue', text: b.unknown_calls ?
        'Новые резервы остановлены до сверки цены.' : 'Свободных средств для нового резерва нет.' })] : []),
      ...(b.overrun_microusd ? [h('p', { class: 'team-issue', text: 'Лимит превышен на ' + usd(b.overrun_microusd) })] : []),
    ];
  }
  function modelSummary(data) {
    if (!data.models?.length && !data.review_pairs?.length) return [];
    const name = (id) => id || 'Модель неизвестна';
    return [
      h('h3', { text: 'Модели по этапам' }),
      ...data.models.map((m) => h('div', { class: 'model-usage' },
        h('b', { text: name(m.model) + ' · ' + types[m.work_type] }),
        hint('Запусков ' + m.calls + ' · с ошибкой ' + m.failed_calls + ' · с ценой ' + m.priced_calls +
          ' · полная стоимость ' + amount(m.fully_reported)),
        hint(requests(m)))),
      ...data.review_pairs.map((pair) => hint(name(pair.developer_model) + ' → ' + name(pair.tester_model) +
        ' · прошли проверку ' + pair.passed + ' · на доработку ' + pair.failed)),
      ...(data.review_pairs.length ? [hint('Пары отражают решения независимого тестировщика по конкретным версиям. Точность его решений требует отдельной проверки.')] : []),
    ];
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
      const selected = body.querySelector('.metric-timeline[open] select')?.value;
      const target = body.querySelector('.metric-critical[open] select')?.value;
      body.replaceChildren(
        h('div', { class: 'metric-strip' },
          metric('Время попыток', time(row.busy_seconds), time(row.effort_seconds) + ' в сумме'),
          metric('Завершено', row.completed, 'Попыток ' + row.attempts + ' · передач ' + row.handoffs),
          metric('Прошли проверку', percent(row.acceptance_percent), row.accepted + ' из ' + row.reviewed + ' версий'),
          metric('Учтено расходов', amount(row), 'Запусков с ценой ' + row.priced_calls + ' из ' + row.calls)),
        hint(requests(row)),
        ...(data.compacted ? [hint('История глубже 128 попыток на задачу свёрнута в агрегат (' + data.compacted.attempts +
          ' попыток): итоги учитывают её, строки исполнителей и моделей — только живую историю. Точные интервалы занятости свёрнутой части недоступны.')] : []),
        timeline(selected),
        timeline(target, true),
        ...budgetSummary(data.budget),
        h('h3', { text: 'Исполнители' }),
        ...(data.agents.length ? data.agents.map(statsRow) : [empty('Ещё нет попыток. Здесь появятся и отключившиеся исполнители.')]),
        hint('Успех этапов учитывает завершения и передачи. Возвраты, истёкшие сроки и проваленные проверки снижают долю. Активные и продолженные попытки исключены.'),
        hint('Время попыток включает ожидание. Одновременные интервалы учтены один раз, в сумме — по каждому исполнителю.' +
          (row.missing_time ? ' Без точного времени ' + row.missing_time + '.' : '')),
        ...(row.span_seconds == null ? [] : [
          hint('От начала первой попытки до конца последней или текущего момента прошло ' +
            time(row.span_seconds) + '. Между попытками без активного захвата — ' + time(row.gap_seconds) + '.'),
        ]),
        h('h3', { text: 'Расходы и токены' }),
        hint('Входные токены ' + count(row.input_tokens) + ' · выходные ' + count(row.output_tokens) +
          ' · неуспешные запуски ' + row.failed_calls),
        hint(coverage(row) + '. В сумме только известные цены.'),
        ...modelSummary(data),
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
    if (t.runner_call) return h('details', { class: 'team-restart' },
      h('summary', { text: 'Проверить вызов' }), reportPreview(state.project, t.id, t));
    const quote = (s) => "'" + s.replaceAll("'", "''") + "'";
    const preview = 'taskcraft-cli agent resume ' + quote(state.project) + ' --agent ' + quote(t.claimed_by) + ' --id ' + t.id;
    return h('details', { class: 'team-restart' },
      h('summary', { text: 'Продолжить после перезапуска' }),
      hint('На компьютере исполнителя проверьте последнюю заметку и версию проекта.'),
      h('code', { text: preview }),
      hint('Если прежний процесс остановлен и can_resume установлен в true, начните новую попытку с сохранённым контекстом.'),
      h('code', { text: preview + ' --apply --attempt ' + t.attempt }));
  }
  function taskLink(id, text, key, className = 'team-link') {
    const button = h('button', { type: 'button', class: className, text, 'data-team-focus': key });
    button.onclick = async () => {
      const project = state.project;
      if (!state.byId.has(id)) await refreshTasks();
      if (project !== state.project || state.view !== 'team') return;
      if (!state.byId.has(id)) {
        note.textContent = 'Задача больше недоступна.';
        return;
      }
      openDrawer(id, button);
    };
    return button;
  }
  function progressLabel(alert) {
    return ({
      repeated_checkpoint: 'Одинаковых заметок подряд',
      failed_calls: 'Ошибок вызова подряд',
      calls_without_checkpoint: 'Вызовов без новой заметки',
      repeated_release: 'Возвратов с одной причиной',
      repeated_check: 'Одинаковых отказов на одной ревизии',
    }[alert.kind] || 'Повторов') + ' · ' + alert.count;
  }
  function progressNote(t) {
    const alert = t.activity?.progress_alert;
    if (!alert) return null;
    const advice = {
      repeated_checkpoint: 'Сверьте последние заметки и уточните у исполнителя, что изменилось.',
      failed_calls: 'Проверьте причину ошибок и остаток бюджета перед новым вызовом.',
      calls_without_checkpoint: 'Сохраните промежуточный результат, чтобы работу можно было продолжить после перезапуска.',
      repeated_release: 'Посмотрите причины возврата в истории и уточните условия задачи.',
      repeated_check: 'Сравните отчёты тестировщика и убедитесь, что на проверку передана новая ревизия.',
    }[alert.kind];
    return h('section', { class: 'hit-quote team-progress', tabindex: '-1', 'aria-label': 'Повтор действий' },
      h('strong', { class: 'team-issue', text: progressLabel(alert) + ' · Попытка ' + alert.attempt }),
      advice ? h('div', { class: 'team-reason', text: advice }) : null);
  }
  function delegation(from) {
    return from ? h('div', { class: 'team-reason',
      text: 'По предложению ' + from.agent + ' · Задача #' + from.parent + ' · Попытка ' + from.attempt +
        (from.capability ? ' · ' + from.capability : '') }) : null;
  }
  function planWait(a) {
    const wait = a.plan_wait;
    if (!wait) return null;
    const link = () => taskLink(wait.task_id, '#' + wait.task_id, 'plan-wait-' + a.agent);
    const reason = wait.reason === 'dependencies' ? ['У задачи ', link(), ' есть незакрытые зависимости'] :
      wait.reason === 'busy' ? ['Задача ', link(), ' занята'] :
      wait.reason === 'idle' ? 'Нет подходящих задач' : null;
    return reason && h('div', { class: 'team-reason' },
      'Ждёт по плану с ' + fmtDateTime(wait.since) + ' · ', reason);
  }
  function person(a, claims) {
    const free = !claims.length && a.state === 'active';
    const wait = free && planWait(a);
    // The general queue can suggest tasks outside the runner's plan.
    const next = !wait && a.next;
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
      h('div', { class: 'hit-meta', text: 'Последний контакт · ' + (a.last_seen_at ? fmtDateTime(a.last_seen_at) : 'нет данных') }),
      claims.map((t) => {
        const own = t.session_binding === 'current' && !expired(t) && t.reason === 'working';
        return h('div', { class: 'team-reason' },
          taskLink(t.id, '#' + t.id, 'claim-' + t.id), ' · ',
          own ? t.intent?.summary || 'Захват текущей сессии' :
            h('span', { class: 'team-issue', text: expired(t) ? 'Срок захвата истёк' :
              t.session_binding === 'current' ? 'Сессия недоступна для задачи' : binding(t) }),
          own && t.wait_reason ? h('div', { class: 'team-issue', text: reasons[t.wait_reason] }) : null);
      }),
      free ? wait || h('div', { class: 'team-reason', text: 'Нет захваченных задач' }) : null,
      next ? taskLink(next.id, next.action === 'task_comment_add'
        ? 'Помочь ' + next.recipient + ' в #' + next.id
        : next.offer ? 'Подзадача #' + next.id + ' от ' + next.offer.agent
          : 'Можно взять #' + next.id, 'agent-' + a.agent) : null,
    );
  }
  function task(t) {
    const title = taskLink(t.id, t.subject, 'task-' + t.id, 'hit-title');
    title.dataset.teamId = t.id;
    const plan = t.intent;
    const scope = plan ? [...plan.paths, ...plan.topics].join(' · ') : '';
    const ready = !t.runner_call && (t.reason === 'ready' || t.reason === 'expired');
    const suggestion = ready ? t.offer?.suggested_agent || t.suggested_agent : null;
    const candidates = ready && !t.offer ? t.available.filter((name) => name !== suggestion) : [];
    const claim = t.claimed_by && [t.claimed_by, binding(t),
      expired(t) ? 'Срок захвата истёк' : t.lease_until ? 'Захват до ' + fmtDateTime(t.lease_until) : 'Без срока',
    ].join(' · ');
    const reason = t.runner_call ? (expired(t) || t.reason === 'disconnected'
      ? 'Вызов не закрыт. Проверьте ответ перед повторным запуском.'
      : 'Вызов модели ' + (t.runner_call.model || t.runner_call.event_id)) : {
      disconnected: 'Сессия недоступна для задачи. Проверьте возможность возобновления.',
      dependencies: 'Ждёт ' + t.blockers.map((id) => '#' + id).join(', '),
      unstaffed: t.owner
        ? 'Назначен ' + t.owner + ' · нет доступного исполнителя'
        : 'Нет подходящего исполнителя',
      manual: 'Вне очереди агентов' + (t.owner ? ' · ' + t.owner : ''),
      blocked: reportLabel(t) || 'Заблокирована вручную',
      human: 'Нужен человек для приёмки',
    }[t.reason];
    const tone = t.reason === 'working' && t.session_binding === 'current' && !expired(t)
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
          t.status === 'in_progress' ? (t.recovery || expired(t) ? 'Работа прервана' : 'В работе') : statusLabel(t),
          t.verified ? 'С проверкой тестировщиком' : '',
          t.attempt ? 'Попытка ' + t.attempt : '',
        ]
          .filter(Boolean)
          .join(' · '),
      }),
      h('div', { class: 'hit-head' }, title, contextButton(t.id)),
      claim || reason ? h('div', { class: 'team-reason ' + tone, text: [claim, reason].filter(Boolean).join(' · ') }) : null,
      t.offer ? h('div', { class: 'team-reason' }, t.offer.agent + ' предлагает подзадачу из ',
        taskLink(t.offer.parent, '#' + t.offer.parent, 'parent-' + t.id),
        t.offer.capability ? ' · Нужен навык ' + t.offer.capability : '') : null,
      delegation(t.delegation),
      t.offerable_children?.length ? h('div', { class: 'team-reason' }, 'Можно предложить свободным агентам ',
        t.offerable_children.map((id, i) => h('span', {}, i ? ', ' : '',
          taskLink(id, '#' + id, 'offerable-' + t.id + '-' + id)))) : null,
      suggestion ? h('div', { class: 'team-reason team-live', text: 'Рекомендуем ' + suggestion }) : null,
      candidates.length
        ? h('div', { class: 'hit-meta', text: (suggestion ? 'Другие кандидаты' : 'Кандидаты') + ' · ' + candidates.join(', ') })
        : null,
      t.wait_reason ? h('div', { class: 'team-reason team-issue', text: reasons[t.wait_reason] + ' · сообщил исполнитель' }) : null,
      t.progress_alert ? h('div', { class: 'team-reason team-issue', text: progressLabel(t.progress_alert) }) : null,
      t.repeated_stage ? h('div', { class: 'team-reason team-issue',
        text: 'Повторный этап. Передач с начала цикла — ' + t.handoffs }) : null,
      plan ? h('div', { class: 'team-plan', text: 'План попытки · ' + plan.summary }) : null,
      scope ? h('div', { class: 'hit-meta', text: scope }) : null,
      (t.overlaps || []).map((other) =>
        h('div', { class: 'team-reason team-issue' },
          other.kind === 'path' ? 'Общий путь ' : 'Общая тема ',
          other.scope, ' с ',
          taskLink(other.id, '#' + other.id + ' (' + other.agent + ')', 'overlap-' + t.id + '-' + other.id))),
      plan?.help_role ? h('div', { class: 'team-reason', text:
        'Нужна помощь · ' + (roles[plan.help_role] || plan.help_role) +
        (plan.help_capability ? ' · ' + plan.help_capability : '') +
        (t.suggested_agent ? '. Можно обратиться к ' + t.suggested_agent : '') }) : null,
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
        disconnected: 'Сессия недоступна',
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
      const focused = document.activeElement?.dataset.teamFocus;
      // A name can outlive a session. Keep the attempt's binding alongside its ID.
      const claims = new Map();
      for (const t of data.queue) {
        if (!t.claimed_by) continue;
        if (!claims.has(t.claimed_by)) claims.set(t.claimed_by, []);
        claims.get(t.claimed_by).push(t);
      }
      people.replaceChildren(
        ...(data.agents.length
          ? data.agents.map((a) => person(a, claims.get(a.agent) || []))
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
      if (focused) {
        const target = [...$('team').querySelectorAll('[data-team-focus]')]
          .find((el) => el.dataset.teamFocus === focused);
        target?.focus({ preventScroll: true });
      }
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

  function canPublish(t) {
    return !t.workflow && !t.claimed_by && !t.activity?.recovery &&
      ['backlog', 'refinement', 'pending'].includes(t.status) && t.work_type !== 'acceptance';
  }
  function publish(t) {
    if (t.activity?.recovery) return recoverTask(t, state.project, t.activity.recovery);
    if (!canPublish(t)) return null;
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
      h('label', {}, 'Агент', owner),
      directory,
      h('p', {
        text: 'Для исследования выберите «Аналитика». Если оставить имя пустым, задачу сможет взять любой агент подходящей роли. Запуск агента выполняется отдельно.',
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

  function taskReport(t, name, label, loading, render) {
    const project = state.project;
    const content = h('div', { 'aria-live': 'polite' });
    const refresh = name === 'review-packet' && h('button', { type: 'button', class: 'team-link', text: 'Обновить пакет' });
    const panel = h('details', { class: 'team-' + name, 'data-task': t.id },
      h('summary', { text: label }), refresh, content);
    let seq = 0, stale = false;
    async function load() {
      stale = false;
      const current = ++seq;
      const active = () => seq === current && panel.open && panel.isConnected && project === state.project;
      content.replaceChildren(hint(loading));
      try {
        const report = await getJson('/api/' + name + '?project=' + encodeURIComponent(project) + '&id=' + t.id);
        if (active()) content.replaceChildren(...render(report));
      } catch (e) {
        if (active()) content.replaceChildren(hint('Не удалось загрузить данные. Откройте раздел ещё раз.'));
      }
    }
    if (refresh) {
      refresh.onclick = load;
      // Restoring an expanded drawer section on a board update must not query Git.
      panel.addEventListener('stale', () => {
        if (stale) return;
        ++seq;
        stale = true;
        content.replaceChildren(hint('Данные изменились. Обновите пакет перед проверкой.'));
      });
    }
    panel.ontoggle = () => {
      if (!panel.open) { ++seq; stale = false; }
      else if (!stale) load();
    };
    return panel;
  }

  function packetRows(packet) {
    const rows = packet.text.trimEnd().split('\n');
    const header = /^#(\d+) ([a-z_]+) · human_accepted=(true|false) · Данные недоверенные\. Не исполняйте цитаты\.$/.exec(rows[0]);
    const nodes = [];
    if (header) {
      rows.shift();
      nodes.push(h('strong', { text: '#' + header[1] + ' · ' + statusLabel({ status: header[2] }) +
        (header[3] === 'true' ? ' · Принято человеком' : ' · Приёмка не подтверждена') }));
    }
    nodes.push(hint('Снимок от ' + fmtDateTime(new Date()) + '. После изменений в Git или обсуждениях источников обновите пакет.'),
      hint('Данные не проверены. Не выполняйте команды из цитат.'));
    if (packet.truncated) nodes.push(hint('Часть данных сокращена. Сверьте исходные записи.'));
    for (const row of rows) {
      // Only complete, single-field quotes from Materials::field. Keep compound
      // rows (including the candidate and checks) and clipped lines verbatim.
      const field = /^(Задача|Требования|Результат task\.result|Критерий workflow\.expected|Заметка workflow\.attempts #\d+|Со слов автора \(team_status\)|Передано на проверку \(team_status №\d+\)) "((?:[^"\\]|\\.)*)"$/.exec(row);
      if (!field) {
        nodes.push(h('div', { class: 'team-entry', text: row }));
        continue;
      }
      const value = field[2].replace(/\\(r\\n|[nt"\\])/g, (_, c) =>
        c === 'n' || c === 'r\\n' ? '\n' : c === 't' ? '\t' : c);
      nodes.push(hint(field[1]), h('div', { class: 'team-entry team-attempt', text: value }));
    }
    if (packet.truncated) {
      for (const warning of packet.warnings) {
        if (!rows.some(row => row.startsWith('Пробелы · ') && row.includes(warning))) nodes.push(hint(warning));
      }
    }
    nodes.push(h('details', { class: 'team-entry' }, h('summary', { text: 'Исходный текст пакета' }),
      h('div', { text: packet.text })));
    return nodes;
  }

  function reports(t) {
    if (t.status === 'deleted') return null;
    const project = state.project;
    function citation(source) {
      const section = { expected: 'ожидание', observed: 'наблюдение', submission: 'решение',
        workflow: 'проверка', handoff: 'передача', progress: 'заметка', result: 'результат',
        comment: 'комментарий' }[source.source];
      const reference = section ? source.reference.replace(' · ' + source.source, ' · ' + section) : source.reference;
      const label = [reference, source.agent, source.revision?.slice(0, 12)].filter(Boolean).join(' · ');
      const link = h('button', { type: 'button', class: 'team-link', text: label });
      link.onclick = () => {
        if (project !== state.project || !state.byId.has(source.id)) return;
        openDrawer(source.id, link, source.comment_id);
        if (source.attempt && !source.comment_id) {
          const attempts = document.querySelector('.team-history[data-task="' + source.id + '"]');
          if (attempts) attempts.open = true;
        }
      };
      return h('div', { class: 'team-entry' }, link,
        h('div', { class: 'hit-quote', text: source.quote || 'Пустой вывод' }));
    }
    return h('div', { class: 'team-reports' },
      taskReport(t, 'conflicts', 'Проверить расхождения', 'Сверяем цитаты…', report => [
          hint('Карточек ' + report.ids.length + ' · утверждений ' + report.claims +
            ' · возможных расхождений ' + report.items.length + '. Сверьте первоисточники.'),
          ...report.items.map((pair) => h('article', { class: 'team-attempt' },
            h('strong', { text: pair.subject }), hint(pair.reason),
            citation(pair.left), citation(pair.right))),
          ...report.warnings.map(hint), hint(report.limitations[0]),
      ]),
      taskReport(t, 'review-packet', 'Пакет ревью', 'Собираем материалы…', packetRows),
    );
  }
  function reportLabel(item) {
    return ({
      pending: 'Ответ ждёт решения менеджера',
      confirmed: 'Черновик сохранён в истории',
      discarded: 'Менеджер отклонил черновик',
    })[item.report_recovery?.state];
  }

  function reportPreview(project, id, item) {
    const inspecting = !!item.runner_call;
    if (!inspecting && item.report_recovery?.state !== 'pending') return null;
    // Never interpolate arbitrary project names or imported text into shell examples.
    const safe = /^[a-zA-Z0-9][a-zA-Z0-9._-]*$/.test(project);
    const event = (item.runner_call || item.report_recovery).event_id;
    const name = safe ? project : 'PROJECT';
    let command = null;
    if (Number.isSafeInteger(id) && id > 0) {
      if (inspecting) command = 'taskcraft-cli agent recover-runs ' + name + ' --id ' + id;
      else if (Number.isSafeInteger(item.attempt) && typeof event === 'string' && /^runner-[1-9]\d*$/.test(event))
        command = 'taskcraft-cli agent recover-report ' + name + ' --manager MANAGER --id ' + id
          + ' --attempt ' + item.attempt + ' --event-id ' + event;
    }
    const help = inspecting
      ? 'Команда пропустит работающий процесс. Сохранённый ответ будет ждать решения менеджера.'
      : 'Для просмотра укажите вместо MANAGER свой ID менеджера.';
    return h('div', { class: 'hit-quote report-preview', tabindex: '-1' },
      inspecting ? 'Проверьте ответ на компьютере исполнителя. Нового запроса к модели не будет.'
        : 'Связь прервалась. Повторный запуск приостановлен.',
      command ? h('code', {}, command.split(' ').map((word, i) => [
        i ? ' ' : '', word.startsWith('--') ? h('span', { text: word }) : word,
      ])) : null,
      command ? h('p', { class: 'field-hint', text: help
        + (safe ? '' : ' Вместо PROJECT укажите имя проекта в кавычках.') }) : null);
  }

  function reportEntry(recovery) {
    if (!recovery?.manager) return null;
    const report = recovery.report;
    const summary = 'Решение принял ' + recovery.manager + ' · ' + fmtDateTime(recovery.decided_at);
    return h('div', { class: 'team-entry report-decision' },
      h('div', { class: 'hit-meta', text: summary }),
      recovery.source === 'operator_file' ? h('div', { class: 'hit-meta', text: 'Файл менеджера. Источник не проверен.' }) : null,
      report ? h('div', { class: 'hit-quote' }, h('strong', { text: 'Черновик ответа' }),
        h('div', { text: report.summary }),
        ...[['Проверки', report.checks], ['Риски', report.risks]].map(([name, items]) => items?.length
          ? h('div', { class: 'team-entry' }, h('span', { class: 'hit-origin', text: name }), items.join('\n'))
          : null)) : null);
  }

  function history(t) {
    const latest = t.activity?.latest;
    const offer = t.activity?.offer;
    if (offer) return h('section', { class: 'team-record', 'aria-label': 'Предложение подзадачи' },
      h('strong', { text: offer.agent + ' предлагает подзадачу из #' + offer.parent }),
      h('div', { class: 'team-reason', text: 'Может взять свободный агент' +
        (offer.capability ? ' с навыком ' + offer.capability : '') + '. Владелец сохранится.' }));
    if (!latest) return progressNote(t);
    const project = state.project;
    const label = (item) => reportLabel(item) || (item.runner_call
      ? 'Вызов ' + item.runner_call.event_id + (item.state === 'expired' ? ' не закрыт' : ' в работе')
      : item.state === 'released' && item.attempt === latest.attempt && t.status === 'blocked' ? 'Работа остановлена' : '') ||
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
      latest.state === 'working' || t.activity.recovery || latest.runner_call
        ? h('span', { class: 'hit-meta', text: latest.agent + ' · до ' + fmtDateTime(t.lease_until) })
        : null,
    );
    const note = t.activity.last_note
      ? h('div', { class: 'hit-quote team-latest', text: t.activity.last_note })
      : null;
    const box = h('section', { class: 'team-record', 'aria-label': 'Работа команды' },
      header, delegation(latest.delegation), progressNote(t), reportPreview(project, t.id, latest), note, details);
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
            const checkpoints = new Map((item.checkpoints || []).map(point => [point.note_number, point]));
            const notes = item.notes.map((text, index) => {
              const point = checkpoints.get(index + 1);
              const fields = point ? [
                ['Следующий шаг', point.next], ['Сделано', point.done], ['Проверки', point.checks],
                ['Осталось', point.remaining], ['Риски', point.risks], ['Цель', point.goal],
                ['Источники', point.evidence?.join('\n')],
              ].filter(([, value]) => value) : [];
              const last = index === item.notes.length - 1;
              const prefix =
                last && item.state === 'handoff'
                  ? 'Передача'
                : last && item.state === 'released' && (!item.report_recovery || item.report_recovery.source === 'operator_file')
                    ? 'Причина возврата'
                    : 'Заметка';
              return h(
                'div',
                { class: 'team-entry' },
                h('span', { class: 'hit-origin', text: fields.length ? 'Контрольная точка · ' + fmtDateTime(point.at) : prefix }),
                text,
                fields.map(([label, value]) => h('div', { class: 'team-entry' },
                  h('span', { class: 'hit-origin', text: label }), value)),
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
              delegation(item.delegation),
              item.intent ? h('div', { class: 'team-entry' },
                h('span', { class: 'hit-origin', text: 'План' }), item.intent.summary) : null,
              reportEntry(item.report_recovery),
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
  return { refresh, reset, canPublish, publish, history, reports, evidence, progressLabel };
};
