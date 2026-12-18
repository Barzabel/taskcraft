'use strict';
// Project search and copyable Markdown. All stored content goes through text nodes.
window.TaskCraftKnowledge = function ({
  $,
  h,
  state,
  getJson,
  postJson,
  openDrawer,
  closeDrawer,
  refreshTasks,
  statusLabel,
  statusDot,
  copyText,
  updateAddress,
  STATUSES,
  PRIORITIES,
  openSearch,
}) {
  const types = {
    general: 'Общее',
    analysis: 'Аналитика',
    design: 'Дизайн',
    development: 'Разработка',
    testing: 'Тестирование',
    coordination: 'Координация',
    acceptance: 'Приёмка',
  };
  const labels = {
    jira: 'Jira',
    subject: 'Заголовок',
    description: 'Описание',
    result: 'Результат',
    comment: 'Комментарий',
    decision: 'Решение',
    question: 'Ждёт ответа',
    submission: 'Материалы',
    attachment: 'Вложение',
    workflow: 'Проверка',
    journal: 'Журнал',
    handoff: 'Передача',
    progress: 'Ход работы',
    document: 'Документ проекта',
    reference: 'Закреплённый источник',
  };
  const form = $('find-form'),
    input = $('find-query'),
    results = $('find-results'),
    note = $('find-note');
  const dialog = $('brief'),
    copy = $('brief-copy'),
    text = $('brief-text'),
    info = $('brief-note');
  const filters = {};
  const selected = new Map(),
    selection = $('find-selection');
  let sequence = 0,
    timer,
    briefIds = [],
    briefPicks = [],
    briefSequence = 0,
    briefMode = 'brief',
    riskSince = null,
    riskAt = null,
    markdown = '',
    destination = null;
  const sources = window.TaskCraftSources({
    $,
    h,
    state,
    getJson,
    postJson,
    openDrawer,
    refreshTasks,
    statusLabel,
    url,
    button,
    selected,
    labels,
    saved() {
      destination = null;
      selected.clear();
      showSelection();
    },
  });

  function tools(t) {
    const find = button('Найти источники', 'btn btn-quiet', () => {
      closeDrawer();
      destination = t.id;
      selected.delete(t.id);
      showSelection();
      show();
    });
    return [
      h(
        'div',
        { class: 'context-tools' },
        contextButton(t.id, 'Контекст для агента'),
        t.activity?.managed ? null : find,
      ),
      t.activity?.source_ids?.length ? sources.list(t) : null,
    ];
  }

  function button(label, className, action) {
    const b = h('button', { type: 'button', class: className, text: label });
    b.addEventListener('click', action);
    return b;
  }
  function contextButton(id, label = 'Контекст', focus = '', source) {
    return button(label, 'btn btn-quiet', () => {
      briefIds = Array.isArray(id) ? id : [id];
      briefPicks = Array.isArray(id)
        ? id.map((n) => {
            const { focus, source, comment_id } = selected.get(n);
            return { id: n, focus, source, comment_id };
          })
        : [{ id, focus: focus === '*' ? '' : focus, source }];
      dialog.showModal();
      loadContext();
    });
  }
  const riskKey = () => 'taskcraft:risks:seen:' + state.project;
  function lastRiskView() {
    try {
      const saved = Number(localStorage.getItem(riskKey()));
      if (Number.isSafeInteger(saved) && saved > 0 && saved <= Date.now() / 1000) return saved;
    } catch { /* without storage we can still refresh in the current session */ }
    return null;
  }
  function openProjectBrief(mode = 'brief') {
    briefMode = mode;
    riskSince = mode === 'risks' ? lastRiskView() : null;
    riskAt = null;
    briefIds = [];
    briefPicks = [];
    dialog.showModal();
    updateAddress();
    loadContext();
  }
  $('team-brief').onclick = () => openProjectBrief();
  $('team-risks').onclick = () => openProjectBrief('risks');
  $('risk-refresh').onclick = () => {
    if (riskAt) riskSince = riskAt;
    loadContext();
  };
  function projectLink(id, title, current) {
    const link = button('#' + id + ' · ' + title, 'brief-task hit-title', async () => {
      if (!state.byId.has(id)) await refreshTasks();
      if (!dialog.open || current !== briefSequence) return;
      if (!state.byId.has(id)) {
        info.textContent = 'Задача больше недоступна. Обновите сводку.';
        return;
      }
      dialog.close();
      openDrawer(id, $(briefMode === 'risks' ? 'team-risks' : 'team-brief'));
    });
    link.setAttribute('aria-label', 'Открыть задачу #' + id + ' · ' + title);
    return link;
  }
  function riskSource(line) {
    const [source, ...times] = line.split(' · ');
    let label = 'Карточка';
    if (source.startsWith('task_get.pr_watch')) label = 'Проверка PR';
    else if (source.startsWith('work.decisions')) label = 'Вопросы';
    else if (source === 'work.submissions') label = 'Материалы';
    else if (source === 'work.timing.events') label = 'История';
    else if (source.startsWith('team_status.')) label = 'Команда';
    return h('div', { class: 'brief-detail', title: source }, label,
      times.length ? [h('br'), times.join(' · ')] : null);
  }
  function projectBody(data, current) {
    // The server folds user-entered line breaks before producing this Markdown.
    const ids = new Set(data.ids);
    const nodes = [];
    let row = null;
    for (const line of data.text.split('\n')) {
      if (!line) continue;
      const match = /^- #(\d+) · (.+)$/.exec(line);
      if (line.startsWith('### ')) {
        row = null;
        nodes.push(h('h3', { text: line.slice(4) }));
      } else if (match && ids.has(Number(match[1]))) {
        row = h('div', { class: 'brief-row' }, projectLink(Number(match[1]), match[2], current));
        nodes.push(row);
      } else if (row && line.startsWith('  ')) {
        if (briefMode === 'risks' && row.children.length > 1) row.append(riskSource(line.slice(2)));
        else row.append(h('div', { class: row.children.length === 1 ? 'hit-meta' : 'brief-detail', text: line.slice(2) }));
      } else {
        nodes.push(h('div', { class: nodes.length ? 'hit-meta' : 'brief-project', text: line }));
      }
    }
    return nodes;
  }
  function url(path, query) {
    return (
      '/api/' +
      path +
      '?' +
      Object.entries({ project: state.project, ...query })
        .map(([k, v]) => k + '=' + encodeURIComponent(v))
        .join('&')
    );
  }
  async function loadContext() {
    const current = ++briefSequence;
    const project = state.project;
    const projectBrief = !briefIds.length;
    const risks = projectBrief && briefMode === 'risks';
    $('risk-refresh').hidden = !risks;
    $('risk-refresh').disabled = risks;
    text.classList.toggle('is-risk', risks);
    $('brief-title').textContent = projectBrief
      ? (risks ? 'Риски проекта' : 'Сводка проекта')
      : (briefIds.length === 1 ? 'Контекст задачи ' : 'Контекст задач ') +
        briefIds.map((id) => '#' + id).join(', ');
    copy.disabled = true;
    text.classList.toggle('is-project', projectBrief);
    text.textContent = projectBrief ? 'Собираем сводку…' : 'Собираем контекст…';
    info.textContent = '';
    markdown = '';
    try {
      const size = Number($('brief-size').value);
      const data = projectBrief
        ? await getJson(url('team', risks
          ? { risk_chars: size, ...(riskSince ? { risk_since: riskSince } : {}) }
          : { brief_chars: size }))
        : await postJson('/api/context', {
            project: state.project,
            id: briefIds[0],
            picks: briefPicks,
            max_chars: size,
          });
      if (current !== briefSequence || state.project !== project || !dialog.open) return;
      markdown = data.text;
      const body = projectBrief
        ? projectBody(data, current)
        : markdown
            .split('\n')
            .flatMap((line, i) => [
              i ? '\n' : '',
              line.startsWith('### ') ? h('strong', { text: line.slice(4) }) : line,
            ]);
      text.replaceChildren(...body);
      text.scrollTop = 0;
      info.textContent = [
        data.chars + ' симв.',
        data.omitted ? 'Пропущено ' + data.omitted + ' · время просмотра не изменено'
          : data.truncated ? (projectBrief ? 'Сводка сокращена' : 'Выдержки сокращены') : '',
        ...(data.warnings || []),
      ]
        .filter(Boolean)
        .join(' · ');
      copy.disabled = false;
      if (risks && data.omitted === 0 && Number.isSafeInteger(data.as_of)) {
        riskAt = data.as_of;
        try {
          if (riskAt > (lastRiskView() || 0)) localStorage.setItem(riskKey(), String(riskAt));
        } catch { /* no persistent comparison point */ }
      }
    } catch (e) {
      if (current === briefSequence)
        text.textContent =
          (projectBrief ? 'Не удалось собрать сводку. ' : 'Не удалось собрать контекст. ') + e.message;
    } finally {
      if (current === briefSequence) $('risk-refresh').disabled = false;
    }
  }
  $('brief-close').onclick = () => dialog.close();
  dialog.onclose = () => {
    if (dialog.open) return;
    briefSequence++;
    markdown = '';
    text.replaceChildren();
    updateAddress();
  };
  $('brief-size').onchange = loadContext;
  copy.onclick = async () => {
    const current = briefSequence;
    let ok = false;
    try {
      await navigator.clipboard.writeText(markdown);
      ok = true;
    } catch (_) {}
    if (current !== briefSequence) return;
    if (!ok) ok = copyText(markdown);
    if (!ok) {
      const selection = getSelection();
      selection.selectAllChildren(text);
    }
    info.textContent = ok
      ? briefIds.length
        ? 'Контекст скопирован в Markdown'
        : 'Сводка скопирована в Markdown'
      : 'Текст выделен. Скопируйте его вручную.';
  };

  const filterOptions = h('div', { id: 'find-options', class: 'find-options' });
  const toggle = button('Фильтры', 'btn btn-quiet find-toggle', () => {
    toggle.setAttribute('aria-expanded', String(toggle.getAttribute('aria-expanded') !== 'true'));
  });
  toggle.setAttribute('aria-controls', filterOptions.id);
  toggle.setAttribute('aria-expanded', 'false');
  function filter(key, label, values) {
    const select = h(
      'select',
      { 'aria-label': label },
      h('option', { value: '', text: label }),
      Object.entries(values).map(([value, text]) => h('option', { value, text })),
    );
    filters[key] = select;
    filterOptions.append(select);
    select.onchange = () => search();
  }
  const options = (items) => Object.fromEntries(items.map(({ key, label }) => [key, label]));
  const research = button('Исследования', 'btn btn-quiet research-toggle', () => {
    research.setAttribute('aria-pressed', String(research.getAttribute('aria-pressed') !== 'true'));
    search();
  });
  research.setAttribute('aria-pressed', 'false');
  research.title = 'Этапы аналитики и старые исследования по заголовку или результату';
  $('find-filters').append(research, toggle, filterOptions);
  filter('work_type', 'Все типы работ', types);
  filter('source', 'Все источники', labels);
  filter('status', 'Все этапы', options(STATUSES));
  filter('priority', 'Все приоритеты', options(PRIORITIES));
  filter('owner', 'Все исполнители', {});
  const clear = button('Сбросить', 'btn btn-quiet', () => {
    reset();
    input.focus();
  });
  $('find-filters').append(clear);

  function highlight(value, query) {
    const terms = query
      .toLowerCase()
      .replaceAll('ё', 'е')
      .split(/[\s"«»]+/)
      .filter(Boolean);
    const lower = value.toLowerCase().replaceAll('ё', 'е');
    const parts = [];
    let start = 0;
    while (start < value.length) {
      let at = -1,
        length = 0;
      for (const term of terms) {
        const pos = lower.indexOf(term, start);
        if (pos >= 0 && (at < 0 || pos < at || (pos === at && term.length > length))) {
          at = pos;
          length = term.length;
        }
      }
      if (at < 0) break;
      parts.push(value.slice(start, at), h('mark', { text: value.slice(at, at + length) }));
      start = at + length;
    }
    return [...parts, value.slice(start)];
  }
  function showSelection() {
    selection.replaceChildren();
    selection.hidden = !selected.size && !destination;
    if (destination) {
      const target = button('Источники для #' + destination + ' ×', 'btn btn-quiet source-target', () => {
        destination = null;
        showSelection();
      });
      target.title = state.byId.get(destination)?.subject || '';
      selection.append(target);
    }
    for (const [id, { subject, comment_id }] of selected) {
      const remove = button('#' + id + (comment_id ? ' · №' + comment_id : '') + ' ×', 'btn btn-quiet', () => {
        selected.delete(id);
        showSelection();
      });
      remove.title = subject;
      remove.setAttribute('aria-label', 'Убрать задачу #' + id);
      selection.append(remove);
    }
    if (selected.size)
      selection.append(
        contextButton([...selected.keys()], 'Собрать контекст · ' + selected.size + '/5'),
        button('Закрепить в задаче', 'btn btn-primary', () => sources.open(destination)),
      );
    for (const box of results.querySelectorAll('input[data-pick]')) {
      box.checked = selected.has(Number(box.dataset.pick));
      box.disabled = Number(box.dataset.pick) === destination || (!box.checked && selected.size === 5);
    }
    for (const b of results.querySelectorAll('button[data-comment-pick]')) {
      const task = Number(b.dataset.commentPick);
      b.disabled = task === destination || (!selected.has(task) && selected.size === 5);
      b.setAttribute('aria-pressed', selected.get(task)?.comment_id === Number(b.dataset.number));
    }
  }
  function row(hit, query, source) {
    const pick = h('input', {
      type: 'checkbox',
      'data-pick': hit.id,
      'aria-label': 'В подборку #' + hit.id,
      title: 'Добавить в общий контекст',
    });
    pick.onchange = () => {
      if (pick.checked)
        selected.set(hit.id, { subject: hit.subject, focus: query === '*' ? '' : query, source });
      else selected.delete(hit.id);
      showSelection();
    };
    const title = button('', 'hit-title', async () => {
      const project = state.project;
      if (!state.byId.has(hit.id)) await refreshTasks();
      if (state.project !== project || !title.isConnected) return;
      if (!state.byId.has(hit.id)) {
        note.textContent = 'Задача больше недоступна. Повторите поиск.';
        return;
      }
      openDrawer(hit.id, title);
    });
    title.append(...highlight(hit.subject, query));
    return h(
      'article',
      { class: 'find-entry' },
      h(
        'div',
        { class: 'hit-meta' },
        pick,
        '#' + hit.id,
        h('span', { class: 'dot ' + statusDot(hit) }),
        [
          statusLabel(hit),
          types[hit.work_type],
          hit.owner,
          hit.human_accepted ? 'Подтверждено человеком' : '',
        ]
          .filter(Boolean)
          .join(' · '),
      ),
      h('div', { class: 'hit-head' }, title, contextButton(hit.id, 'Контекст', query, source)),
      hit.research_reason ? h('div', { class: 'hit-reason', text: hit.research_reason }) : '',
      hit.matches
        .filter((m) => m.source !== 'subject')
        .map((m) =>
          h(
            'div',
            { class: 'hit-quote' },
            h('span', {
              class: 'hit-origin',
              text: [labels[m.source], m.reference].filter(Boolean).join(' · '),
            }),
            highlight(m.text, query),
            m.comment_id ? commentActions(hit, m.comment_id) : null,
          ),
        ),
    );
  }
  function commentActions(hit, number) {
    const show = button('Открыть №' + number, 'comment-action', () => {
      if (state.byId.has(hit.id)) openDrawer(hit.id, show, number);
      else note.textContent = 'Задача больше недоступна. Повторите поиск.';
    });
    const pick = button('В подборку только №' + number, 'comment-action', () => {
      if (selected.get(hit.id)?.comment_id === number) selected.delete(hit.id);
      else selected.set(hit.id, { subject: hit.subject, source: 'comment', comment_id: number, focus: '' });
      showSelection();
    });
    pick.dataset.commentPick = hit.id;
    pick.dataset.number = number;
    return h('div', { class: 'hit-meta' }, show, pick);
  }
  function empty() {
    note.textContent =
      'Ищите по всем задачам, включая завершённые. Отметьте до пяти задач, чтобы собрать общий контекст.';
    const preset = (label, key, value) =>
      button(label, 'find-preset', () => {
        filters[key].value = value;
        search();
      });
    results.replaceChildren(
      button('Найти аналитику, включая старые задачи', 'find-preset', () => research.click()),
      preset('Принятые решения', 'source', 'decision'),
      preset('Результаты работы', 'source', 'result'),
      preset('Открытые вопросы', 'source', 'question'),
    );
  }
  function reset() {
    sequence++;
    briefSequence++;
    clearTimeout(timer);
    form.reset();
    research.setAttribute('aria-pressed', 'false');
    toggle.setAttribute('aria-expanded', 'false');
    toggle.textContent = 'Фильтры';
    destination = null;
    sources.reset();
    selected.clear();
    showSelection();
    for (const f of Object.values(filters)) f.classList.remove('selected');
    if (dialog.open) dialog.close();
    empty();
  }
  async function search(offset = 0) {
    clearTimeout(timer);
    const current = ++sequence;
    const q = input.value.trim().replace(/[«»]/g, '"');
    const params = { q, offset };
    let hasFilter = research.getAttribute('aria-pressed') === 'true';
    if (hasFilter) params.research = 'true';
    for (const [k, f] of Object.entries(filters)) {
      f.classList.toggle('selected', !!f.value);
      if (f.value) {
        params[k] = f.value;
        hasFilter = true;
      }
    }
    const active = Object.values(filters).filter((f) => f.value).length;
    toggle.textContent = active ? 'Фильтры · ' + active : 'Фильтры';
    if (!q && !hasFilter) {
      empty();
      return;
    }
    if (!offset) results.replaceChildren();
    note.textContent = 'Ищем…';
    try {
      const data = await getJson(url('search', params));
      if (current !== sequence) return;
      const counts = Object.entries(data.by_status).map(([key, n]) => statusLabel({ status: key }) + ' ' + n);
      note.textContent = [
        data.total ? 'Найдено задач: ' + data.total : 'Совпадений нет. Измените запрос или снимите фильтры.',
        ...counts,
        ...data.warnings.slice(0, 2),
        data.warnings.length > 2 ? 'Ещё предупреждений: ' + (data.warnings.length - 2) : '',
      ]
        .filter(Boolean)
        .join(' · ');
      let list = results.querySelector('.find-list');
      if (!list && data.hits.length) {
        list = h('div', { class: 'find-list' });
        results.append(list);
      }
      results.querySelector('.find-more')?.remove();
      const rows = data.hits.map((hit) => row(hit, q, params.source));
      list?.append(...rows);
      showSelection();
      if (offset) rows[0]?.querySelector('.hit-title').focus();
      if (data.next_offset != null)
        results.append(button('Показать ещё', 'btn find-more', () => search(data.next_offset)));
    } catch (e) {
      if (current === sequence)
        note.textContent = e.network ? 'Нет связи с TaskCraft. Повторите поиск.' : e.message;
    }
  }
  form.onsubmit = (e) => {
    e.preventDefault();
    search();
  };
  input.oninput = () => {
    sequence++;
    clearTimeout(timer);
    timer = setTimeout(search, 260);
  };
  function refreshOwners() {
    const owner = filters.owner;
    const current = owner.value;
    const people = new Set(state.tasks.map((t) => t.owner).filter(Boolean));
    if (current) people.add(current);
    owner.replaceChildren(
      h('option', { value: '', text: 'Все исполнители' }),
      ...[...people]
        .sort((a, b) => a.localeCompare(b, 'ru'))
        .map((value) => h('option', { value, text: value })),
    );
    owner.value = current;
  }
  function show() {
    if (!state.project) return;
    openSearch();
    refreshOwners();
    input.focus();
    input.select();
  }
  $('search-nav').onclick = show;
  document.addEventListener('keydown', (e) => {
    if (
      e.defaultPrevented ||
      e.ctrlKey ||
      e.metaKey ||
      e.altKey ||
      document.querySelector('dialog[open],.drawer-root:not([hidden])')
    )
      return;
    if (
      e.key === '/' &&
      !e.target.closest('input,textarea,select,[contenteditable]') &&
      $('project-form').hidden
    ) {
      e.preventDefault();
      show();
    } else if (e.key === 'Escape' && state.view === 'search' && $('selector-list').hidden) {
      e.preventDefault();
      $('board-nav').click();
    }
  });
  empty();
  return {
    reset, contextButton, types, tools, refreshOwners, openProjectBrief,
    pinComment: sources.pinComment,
    openSummary: () => dialog.open && briefIds.length === 0 ? briefMode : null,
  };
};
