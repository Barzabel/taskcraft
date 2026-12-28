'use strict';
// The workspace is a view over the individual projects. A task key always includes its project.
window.TaskCraftWorkspace = function ({
  projectFocus,
  $, h, state, statusLabel, statusDot, priorityInfo, fmtDateTime, postJson, openDrawer,
  renderState, loadProjects, showView, selectTask, chooseProject, focusProject, openProjectCreate, updateAddress,
}) {
  const date = new Intl.DateTimeFormat('ru-RU', { day: 'numeric', month: 'short' });
  const clean = text => String(text ?? '').toLocaleLowerCase('ru').replaceAll('ё', 'е').trim();
  const recent = (a, b) => b.updated_at.localeCompare(a.updated_at) || b.id - a.id;
  const projectOrder = (a, b) => Number(b.primary) - Number(a.primary)
    || Number(b.open_count > 0) - Number(a.open_count > 0)
    || (b.latest_at || b.created_at).localeCompare(a.latest_at || a.created_at)
    || a.name.localeCompare(b.name, 'ru');
  const projects = () => [...state.projects].sort(projectOrder);
  // Keep the first couple of empty boards in view while the workspace is being set up.
  const historical = p => !p.primary && !p.unavailable && p.name !== state.project &&
    !p.open_count && !p.inbox_count && (state.projects.length > 2 || state.projects.some(item => item.task_count));
  function groups() {
    const active = [], history = [];
    for (const p of projects()) {
      if (!p.unavailable) (historical(p) ? history : active).push(p);
    }
    return { active, history };
  }
  const isWorkspace = () => ['projects', 'workspace'].includes(state.view);
  const selected = () => !state.catalogError && !state.settingsError && state.projects.find(p => p.primary && !p.unavailable);
  const option = (value, text) => h('option', { value, text });
  const span = (text, cls) => h('span', { text, class: cls });
  const action = (label, cls, click) => {
    const btn = h('button', { type: 'button', class: cls, text: label });
    btn.addEventListener('click', click);
    return btn;
  };
  function shortDate(value) {
    const d = new Date(value);
    return Number.isNaN(d.getTime()) ? '—' : date.format(d);
  }
  function matches(task, raw) {
    const key = clean(task.jira_key || task.jira?.key);
    const query = raw.trim();
    if (/^[a-z][a-z0-9+.-]*:\/\//i.test(query)) {
      const link = /^(.+)\/browse\/([a-zA-Z][a-zA-Z0-9_]{0,63}-[1-9]\d{0,17})\/?$/.exec(query.split(/[?#]/, 1)[0]);
      if (!link || key !== link[2].toLowerCase() || link[1].endsWith('/') || /\s/.test(query)) return false;
      const site = window.TaskCraftJiraSite(link[1]);
      return !!site && site === window.TaskCraftJiraSite(task.jira_site || task.jira?.base_url);
    }
    const terms = clean(raw).split(/\s+/);
    const haystack = clean([task.subject, task.owner, task.project, key, statusLabel(task)].join(' '));
    return terms.every(q => {
      if (/^#\d+$/.test(q)) return q === '#' + task.id;
      if (/^[a-z][a-z0-9_]*-\d+$/.test(q)) return key ? key === q : haystack.split(/[^a-z0-9_-]+/).includes(q);
      return haystack.includes(q);
    });
  }
  function taskRow(t, global) {
    const key = JSON.stringify([t.project, t.id]);
    const priority = priorityInfo(t);
    const jiraKey = t.jira_key || t.jira?.key;
    const site = jiraKey && window.TaskCraftJiraSite(t.jira_site || t.jira?.base_url);
    const button = h('button', { type: 'button', class: 'task-line', 'data-row': key, 'data-status': t.status },
      span('#' + t.id, 'line-id'),
      h('span', { class: 'line-label' }, t.parent ? span('↳ #' + t.parent, 'line-parent') : null,
        jiraKey && t.subject !== jiraKey ? span(jiraKey, 'jira-key') : null,
        span(t.subject, 'line-subject'),
        site ? span(site.slice(8), 'jira-site') : null,
        ['critical','high'].includes(priority.key)
          ? h('span', { class: 'line-priority', 'data-priority': priority.key, text: priority.label }) : null),
      global ? span(t.project, 'line-project') : null,
      h('span', { class: 'line-status' }, h('span', { class: 'dot ' + statusDot(t), 'aria-hidden': 'true' }), statusLabel(t)),
      span(t.owner || 'Без исполнителя', 'line-owner'),
      h('time', { datetime: t.updated_at, title: fmtDateTime(t.updated_at), text: shortDate(t.updated_at) }));
    button.addEventListener('click', () => global ? selectTask(t, button) : openDrawer(t.id, button));
    return button;
  }
  function taskLines(rows, global) {
    const titles = ['№', 'Задача', ...(global ? ['Проект'] : []), 'Этап', 'Исполнитель', 'Изменено'];
    return h('div', { class: 'task-lines' + (global ? ' global-lines' : '') },
      h('div', { class: 'task-line line-head', 'aria-hidden': 'true' }, titles.map(label => span(label))),
      rows.map(t => taskRow(t, global)));
  }
  function replaceLines(root, nodes) {
    const focus = root.contains(document.activeElement) && document.activeElement.dataset.row;
    root.replaceChildren(...nodes);
    if (focus) Array.from(root.querySelectorAll('[data-row]'))
      .find(row => row.dataset.row === focus)?.focus({ preventScroll: true });
  }
  function projectOptions(select, placeholder, pinned = null) {
    const value = pinned ?? select.value;
    const { active, history } = groups();
    const item = p => option(p.name, p.name + (p.primary ? ' (основной)' : ''));
    select.replaceChildren(...(placeholder ? [option('', placeholder)] : []), ...active.map(item));
    if (history.length) select.append(h('optgroup', { label:'Без открытых задач' }, history.map(item)));
    if (value && !Array.from(select.options).some(o => o.value === value) &&
        (pinned || select.id === 'workspace-project')) {
      const missing = option(value, value + ' (недоступен)');
      missing.disabled = true;
      select.prepend(missing);
    }
    if (value && Array.from(select.options).some(o => o.value === value)) select.value = value;
  }
  function alignFilter(name) {
    const select = $('workspace-project');
    if (!select.value || select.value === name) return;
    projectOptions(select, 'Все проекты');
    select.value = name;
    $('workspace-scroll').scrollTop = 0;
    cap = 80;
  }

  let scope = 'open', cap = 80, signature = '', projectKey = '', showHistory = false, mine = false;
  function showTasks(list, info) {
    const search = $('workspace-filter').value;
    const project = $('workspace-project').value;
    const loaded = list.every(p => p.unavailable || Array.isArray(p.tasks));
    const rows = list.filter(p => !p.unavailable && (!project || p.name === project))
      .flatMap(p => (p.tasks || []).map(t => ({ ...t, project: p.name })))
      .filter(t => (!mine || t.owner === 'Я') && matches(t, search)).sort(recent);
    const open = rows.filter(t => t.status !== 'completed').sort((a,b) =>
      Number(b.status === 'in_progress') - Number(a.status === 'in_progress'));
    const done = rows.filter(t => t.status === 'completed');
    const filtered = scope === 'open' ? open : scope === 'completed' ? done : rows;
    const nodes = [];
    if (!loaded) {
      info.textContent = 'Загружаем задачи…';
      return nodes;
    }
    if (project && !list.some(p => p.name === project && !p.unavailable)) {
      info.textContent = 'Проект «' + project + '» недоступен';
      return [h('p', { class:'list-empty' }, 'Выберите другой проект или дождитесь обновления.')];
    }
    info.textContent = scope === 'completed' ? 'Готово ' + done.length + ' из ' + rows.length
      : 'Открыто ' + open.length + ' из ' + rows.length;
    if (project) info.append(action('Открыть доску «' + project + '»', 'link-action open-filtered', () => chooseProject(project)));
    if (filtered.length) nodes.push(taskLines(filtered.slice(0, cap), true));
    else if (!open.length && scope === 'open' && done.length) {
      nodes.push(h('p', { class: 'list-empty', text: 'Открытых задач нет' }));
    } else if (scope === 'completed' && open.length) {
      const show = () => {
        const button = $('workspace-scope').querySelector('[data-scope=open]');
        button.click();
        button.focus();
      };
      nodes.push(h('p', { class:'list-empty' }, 'Завершённых задач нет.',
        action('Показать открытые', 'btn btn-quiet', show)));
    } else if (clean(search)) {
      nodes.push(h('p', { class:'list-empty' }, 'По запросу ничего не найдено.',
        action('Сбросить поиск', 'btn btn-quiet', () => {
          $('workspace-filter').value = '';
          resetResults();
          $('workspace-filter').focus();
        })));
    } else if (mine) {
      nodes.push(h('p', { class:'list-empty' }, 'Нет задач с исполнителем «Я».',
        action('Показать всех исполнителей', 'btn btn-quiet', () => {
          $('only-mine').click();
          $('only-mine').focus();
        })));
    } else {
      nodes.push(h('p', { class:'list-empty', text:'Здесь пока нет задач' }));
    }
    if (filtered.length > cap) nodes.push(action('Ещё задачи (' + (filtered.length - cap) + ')', 'btn btn-quiet more-lines', () => {
      cap += 80;
      draw();
      $('workspace-results').querySelectorAll('button.task-line')[cap - 80]?.focus();
    }));
    if (scope === 'open' && open.length < 8 && done.length) {
      const other = h('h2', { class: 'lines-section' }, 'Недавно завершённые',
        action('Все готовые', 'link-action', () => $('workspace-scope').querySelector('[data-scope=completed]').click()));
      nodes.push(other, taskLines(done.slice(0, 5), true));
    }
    return nodes;
  }
  function projectLine(p) {
    const open = h('button', { type: 'button', class: 'project-link', disabled: p.unavailable, 'data-row': p.name },
      h('span', { class: 'project-glyph', 'aria-hidden': 'true' }),
      span(p.name, 'project-link-name'),
      p.primary ? span('Основной', 'primary-label') : null);
    open.addEventListener('click', () => chooseProject(p.name));
    const meta = p.unavailable ? 'Ошибка чтения' : !p.task_count ? 'Пока нет задач' :
      p.open_count ? 'Открыто ' + p.open_count + ' из ' + p.task_count : 'Готово ' + p.task_count + ' из ' + p.task_count;
    const track = h('span', { class: 'project-progress', 'aria-hidden': 'true' });
    if (p.task_count) {
      for (const [type, count] of [['done', p.task_count - p.open_count], ['active', p.open_count-p.blocked_count], ['blocked', p.blocked_count]]) {
        if (count) {
          const segment = h('i', { class: type });
          segment.style.flexGrow = String(count);
          track.append(segment);
        }
      }
    }
    const set = !state.settingsError && !state.catalogError && !p.unavailable && !p.primary
      ? action('Сделать основным', 'link-action change-primary', () => primaryDialog(p.name)) : null;
    set?.setAttribute('aria-label', 'Сделать основным проект ' + p.name);
    const stamp = p.latest_at || p.created_at;
    return h('div', { class: 'project-line' }, open,
      h('span', { class: 'project-count' }, meta,
        p.inbox_count ? span('Ждут решения ' + p.inbox_count, 'inbox-note') : null,
        p.blocked_count ? span('Заблокировано ' + p.blocked_count, 'blocked-note') : null),
      track, h('time', { title: fmtDateTime(stamp), text: shortDate(stamp) }), set, projectFocus.line(p, selectTask));
  }
  function showProjects(list, info) {
    const q = clean($('workspace-filter').value);
    const filtered = list.filter(p => clean(p.name).includes(q));
    const active = [], old = [];
    for (const p of filtered) (historical(p) ? old : active).push(p);
    info.textContent = q ? 'Найдено проектов ' + filtered.length : 'С открытыми задачами ' + filtered.filter(p => p.open_count).length + ' из ' + list.length;
    // The chosen board may have disappeared while the catalog was open.
    if (!q && old.length && !active.some(p => !p.unavailable)) return filtered.map(projectLine);
    active.sort((a,b) => projectFocus.order(a) - projectFocus.order(b));
    const nodes = active.map(projectLine);
    if (old.length) {
      const details = h('details', { class: 'project-history', open: showHistory || !!q },
        h('summary', {}, 'Без открытых задач', span(old.length, 'rail-count')), old.map(projectLine));
      details.addEventListener('toggle', () => { if (!q && details.isConnected) showHistory = details.open; });
      nodes.push(details);
    }
    if (!nodes.length) nodes.push(h('p', { class: 'list-empty', text: 'Проектов с таким названием нет' }));
    return nodes;
  }
  // loadProjects publishes a new array on each successful catalog read.
  // A fast reopen after a 409 must not reuse the rejected snapshot.
  const rejectedCatalogs = new WeakSet();
  let syncPrimaryDialog;
  function primaryDialog(value) {
    const select = $('primary-select'), dialog = $('primary-dialog');
    const save = $('primary-save'), error = $('primary-error');
    const expected = state.primary || '';
    const choices = projects().filter(p => !p.unavailable);
    if (value && !choices.some(p => p.name === value)) return;
    select.replaceChildren(...choices.map(p => option(p.name, p.name)), option('', 'Без основного проекта'));
    select.value = value ?? selected()?.name ?? choices[0]?.name ?? '';
    // Escape closes the native dialog. Reopening it installs a new sync function.
    const current = () => dialog.open && syncPrimaryDialog === sync;
    let busy = false, conflict = false, failed = false;
    function sync() {
      const unreadable = state.settingsError || state.catalogError;
      const stale = rejectedCatalogs.has(state.projects);
      if (!busy && !unreadable && (state.primary || '') !== expected) conflict = true;
      const missing = select.value && !state.projects.some(p => p.name === select.value && !p.unavailable);
      const message = conflict ? 'Основной проект изменился. Закройте окно и проверьте выбор.' :
        unreadable ? 'Не удалось проверить настройки. Обновите список проектов.' :
        stale ? 'Дождитесь обновления списка проектов.' :
        missing ? 'Выбранный проект недоступен. Проверьте список проектов.' :
        failed ? 'Не удалось сохранить выбор. Проверьте связь и повторите попытку.' : '';
      error.hidden = !message;
      if (error.textContent !== message) error.textContent = message;
      $('primary-explain').textContent = select.value
        ? 'Новые задачи в общем списке и команды без проекта будут предлагать этот проект. Агенты через MCP не смогут создавать отдельные проекты. Текущие задачи останутся на месте.'
        : 'Агенты снова смогут создавать проекты. Текущие задачи останутся на месте.';
      select.disabled = busy || conflict;
      save.disabled = busy || conflict || stale || !!unreadable || !!missing || select.value === expected;
    }
    syncPrimaryDialog = sync;
    select.onchange = () => { failed = false; sync(); };
    sync();
    $('primary-form').onsubmit = async event => {
      event.preventDefault();
      if (!current()) return;
      sync();
      if (save.disabled) return;
      busy = true;
      failed = false;
      sync();
      try {
        await postJson('/api/workspace', { primary: select.value, expected });
        if (!current()) return;
        dialog.close();
      } catch (e) {
        if (!current()) return;
        busy = false;
        conflict = e.status === 409;
        if (conflict) rejectedCatalogs.add(state.projects);
        failed = !conflict;
        sync();
        if (!conflict) return;
      }
      // The write is settled. A failed catalog read must not become a write error.
      await loadProjects(false).catch(() => {});
      renderState();
    };
    dialog.showModal();
  }
  $('primary-cancel').onclick = () => $('primary-dialog').close();
  const narrow = matchMedia('(max-width: 620px)');
  function searchHints() {
    const catalog = state.view === 'projects';
    const hint = narrow.matches ? 'Найти задачу' : 'Задача, #номер, исполнитель';
    const details = 'Введите название, номер с #, имя исполнителя, ключ Jira или полную ссылку на задачу Jira.';
    $('board-filter').placeholder = hint;
    $('board-filter').setAttribute('aria-description', details);
    $('workspace-filter').placeholder = catalog ? 'Найти проект' : hint;
    $('workspace-filter').setAttribute('aria-description', catalog ? 'Введите название проекта.' : details);
  }
  narrow.addEventListener('change', searchHints);
  searchHints();
  function draw() {
    const catalog = state.view === 'projects';
    const list = projects();
    const primary = selected();
    const key = JSON.stringify([catalog, state.primary, state.settingsError, state.catalogError,
      list.map(p => [p.name, p.unavailable, historical(p)])]);
    if (key !== projectKey) {
      projectKey = key;
      $('only-mine').hidden = $('workspace-scope').hidden = $('workspace-project').hidden = catalog;
      searchHints();
      $('workspace-filter').setAttribute('aria-label', catalog ? 'Поиск проектов' : 'Поиск по всем проектам');
      projectOptions($('workspace-project'), 'Все проекты');
      const strip = $('primary-strip');
      strip.hidden = !!state.settingsError || state.catalogError || (!catalog && !!primary);
      const title = primary ? 'Основной проект' : state.primary ? 'Основной проект недоступен' : 'Куда добавлять новые задачи?';
      const note = primary ? 'Агенты продолжают работу здесь. Новые проекты создаёт человек.' :
        'Выберите один проект для команды. Этапы, исследования и проверки можно вести в подзадачах.';
      strip.replaceChildren(h('div', {}, h('strong', {}, title, primary ? span(primary.name, 'primary-name') : null),
        h('p', { text: note })), action(primary ? 'Изменить' : 'Выбрать проект', 'btn btn-quiet', () => primaryDialog()));
    }
    const next = JSON.stringify([key, list, scope, mine, cap, $('workspace-filter').value, $('workspace-project').value]);
    if (next === signature) return;
    signature = next;
    const info = $('workspace-info');
    const nodes = catalog ? showProjects(list, info) : showTasks(list, info);
    const unavailable = list.filter(p => p.unavailable);
    if (unavailable.length) info.append(span('Недоступно проектов ' + unavailable.length, 'blocked-note'));
    replaceLines($('workspace-results'), nodes);
  }
  function resetResults() {
    $('workspace-scroll').scrollTop = 0;
    cap = 80;
    draw();
  }
  $('workspace-filter').addEventListener('input', resetResults);
  $('workspace-project').onchange = () => {
    focusProject($('workspace-project').value);
    resetResults();
    updateAddress();
  };
  $('only-mine').onclick = () => {
    mine = !mine;
    $('only-mine').setAttribute('aria-pressed',String(mine));
    resetResults();
  };
  for (const btn of $('workspace-scope').children) btn.onclick = () => {
    scope = btn.dataset.scope;
    for (const other of $('workspace-scope').children) other.setAttribute('aria-pressed', String(other === btn));
    resetResults();
  };
  function visit(view) {
    if (!state.projects.length) return;
    if (state.view !== view) {
      $('workspace-filter').value = '';
      $('workspace-scroll').scrollTop = 0;
      cap = 80;
    }
    showView(view);
  }
  $('workspace-nav').onclick = $('crumb-home').onclick = () => visit('workspace');
  $('projects-nav').onclick = () => visit('projects');
  $('catalog-create').onclick = e => openProjectCreate(e.currentTarget);

  let layout = 'board', listKey = '', batch = null;
  // Keep the selection local to the current project and tab. A task number
  // alone is never sufficient for matching a row after changing projects.
  function setBatch(ids) {
    batch = ids.length > 1 ? { project:state.project, ids:new Set(ids) } : null;
    $('list-view').scrollTop = 0;
  }
  const hasBatch = () => !!batch && batch.project === state.project;
  const layoutKey = () => 'taskcraft.layout.' + state.project;
  function resetBoard() {
    layout = 'board';
    try { if (localStorage.getItem(layoutKey()) === 'list') layout = 'list'; } catch {}
    $('board-filter').value = '';
    setBatch([]);
    listKey = '';
  }
  function boardLayout() {
    const active = state.view === 'board' && state.tasks.length > 0;
    const showList = active && layout === 'list';
    const selection = hasBatch() ? batch.ids : null;
    $('jira-batch').hidden = !active || !selection;
    $('list-view').hidden = !showList;
    $('board-filter-empty').hidden = true;
    if (!active) return;
    $('kanban-mode').setAttribute('aria-pressed', String(!showList));
    $('list-mode').setAttribute('aria-pressed', String(showList));
    $('empty-toggle').hidden = showList || !!state.stage;
    const search = $('board-filter').value;
    const filtering = !!selection || !!clean(search);
    const rows = state.tasks.filter(t => (!selection || selection.has(t.id)) &&
      (!state.stage || state.stage === t.status) && (!search || matches(t, search)));
    if (selection) {
      const summary = 'Из Jira · ' + rows.length + ' из ' + selection.size;
      if ($('jira-batch-count').textContent !== summary) $('jira-batch-count').textContent = summary;
    }
    const empty = !rows.length && (showList || filtering);
    $('board-filter-empty').hidden = !empty;
    $('board-wrap').hidden = showList || empty;
    if (!showList) {
      // Filtering hides existing nodes without changing the task set or drag targets.
      const visible = filtering ? new Set(rows.map(t => t.id)) : null;
      for (const card of $('board').querySelectorAll('.card')) {
        card.hidden = !!visible && !visible.has(Number(card.dataset.id));
      }
      for (const col of $('board').querySelectorAll('.col')) {
        const n = col.querySelectorAll('.card:not([hidden])').length;
        const count = col.querySelector('.col-count');
        if (count.textContent !== String(n)) count.textContent = String(n);
        col.classList.toggle('no-match', filtering && !$('show-empty').checked && !n);
      }
      return;
    }
    const key = JSON.stringify([state.project, rows.map(t => [t.id,t.subject,t.parent,t.status,t.priority,t.owner,t.updated_at,statusLabel(t),t.jira?.base_url,t.jira?.key])]);
    if (key !== listKey) {
      listKey = key;
      replaceLines($('list-view'), rows.length ? [taskLines(rows, false)] : []);
    }
  }
  for (const name of ['kanban', 'list']) $(name + '-mode').onclick = () => {
    layout = name === 'list' ? 'list' : 'board';
    try { localStorage.setItem(layoutKey(),layout); } catch {}
    renderState();
  };
  $('board-filter').oninput = boardLayout;
  $('clear-jira-batch').onclick = $('reset-board-filter').onclick = () => {
    setBatch([]);
    $('board-filter').value = '';
    $('board-nav').click();
    $('board-filter').focus();
  };
  function render() {
    if ($('primary-dialog').open) syncPrimaryDialog();
    const all = isWorkspace();
    $('workspace-view').hidden = !all;
    $('workspace-nav').setAttribute('aria-current', state.view === 'workspace' ? 'page' : 'false');
    $('projects-nav').setAttribute('aria-current', state.view === 'projects' ? 'page' : 'false');
    $('new-task-btn').hidden = state.view === 'projects' || !state.projects.length ||
      (state.view === 'board' && !!$('empty-task-create'));
    $('catalog-create').hidden = state.view !== 'projects';
    $('jira-open').hidden = !['workspace', 'board'].includes(state.view) || !state.projects.length;
    $('crumb-current').textContent = all ? 'Обзор' : state.view === 'board' ? 'Задачи проекта' : state.project || 'Начало работы';
    $('crumb-current').title = !all ? $('src-path').textContent : '';
    $('crumb-home').disabled = $('workspace-nav').disabled = $('projects-nav').disabled = !state.projects.length;
    $('projects-total').textContent = state.projects.length;
    $('open-total').textContent = state.projects.reduce((sum,p) => sum + (p.open_count || 0), 0);
    const inboxCount = state.projects.reduce((sum, p) => sum + (p.inbox_count || 0), 0);
    $('inbox-count').textContent = inboxCount || '';
    $('inbox-nav').setAttribute('aria-label', inboxCount ? 'Входящие, ожидают решения ' + inboxCount : 'Входящие');
    $('inbox-nav').classList.toggle('has-actions', inboxCount > 0);
    $('selector-btn').classList.toggle('is-primary', selected()?.name === state.project);
    projectFocus.refresh();
    if (all) draw();
    boardLayout();
  }
  return { isWorkspace, selected, projects, historical, groups, projectOptions, alignFilter, primaryDialog, render, resetBoard, boardLayout, hasBatch, setBatch };
};
