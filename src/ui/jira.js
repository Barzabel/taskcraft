'use strict';
// The preview and apply steps use the same local payload. No browser request is sent to Jira.

// Reject ambiguous input before URL can discard dot segments or normalize a short IP.
// The installation path is case-sensitive, even on the same host.
window.TaskCraftJiraSite = function (raw) {
  if (typeof raw !== 'string' || raw.length > 512 || /[\x00-\x1f\x7f]/.test(raw) ||
      !/^https:\/\/[^/@\\%?#\s]+(?:\/[a-zA-Z0-9_.-]+)*\/?$/i.test(raw)) return '';
  const [authority, ...path] = raw.slice(8).split('/');
  if (authority.endsWith(':') || path.some(part => ['.', '..', 'browse'].includes(part))) return '';
  try {
    const url = new URL(raw), host = url.hostname;
    if (!host || url.port === '0') return '';
    if (!host.startsWith('[')) {
      if (host.length > 253 || host.split('.').some(label =>
        !/^[a-z0-9-]{1,63}$/.test(label) || label.startsWith('-') || label.endsWith('-'))) return '';
      if (/^\d+(?:\.\d+){3}$/.test(host) && authority.split(':')[0] !== host) return '';
    }
    return url.href.replace(/\/$/, '');
  } catch { return ''; }
};

window.TaskCraftJira = function ({ $, h, state, workspace, postJson, imported }) {
  const dialog = $('jira-dialog'), form = $('jira-form'), target = $('jira-project');
  const text = $('jira-text'), site = $('jira-site'), file = $('jira-file');
  const submit = $('jira-submit'), back = $('jira-back'), drop = $('jira-drop'), issue = $('jira-error');
  const fileLabel = $('jira-filename').textContent;
  const maxBytes = 2 * 1024 * 1024;
  let plan = null, busy = false, complete = false, fileRead = 0, fileError = false, availableIds = [];
  const fail = s => { issue.hidden = false; issue.textContent = s; };
  const labels = { create:'Новая', update:'Обновить сведения', unchanged:'Без изменений',
    deleted:'Ранее удалена', duplicate:'Повтор в файле' };
  function source(t) {
    // Treat stored/edited records as untrusted even after a validated import.
    if (!t.jira) return null;
    const { key, summary, status } = t.jira;
    const site = window.TaskCraftJiraSite(t.jira.base_url);
    const link = h('span', { class:'jira-key', text:key });
    if (site && /^[A-Z][A-Z0-9_]{0,63}-[1-9]\d{0,17}$/.test(key)) {
      const href = site + '/browse/' + key;
      link.replaceChildren(h('a', { href, target:'_blank', rel:'noopener noreferrer', text:key + ' ↗', title:href }));
    }
    return h('section', { class:'jira-source' },
      h('div', {}, h('strong', { text:'Jira' }), link,
        site ? h('span', { class:'jira-site', text:site.slice(8) }) : null,
        h('span', { text:status || 'Статус не указан' })),
      summary && summary !== t.subject ? h('p', { text:summary }) : null,
      h('small', { text:'По данным последнего импорта. Статус TaskCraft ведётся отдельно.' }));
  }
  function preview(data, applied = false) {
    plan = data;
    complete = applied;
    $('jira-fields').hidden = true;
    $('jira-plan').hidden = false;
    $('jira-title').textContent = complete ? 'Перенос завершён' : 'Проверьте задачи';
    $('jira-destination').textContent = data.base_url + ' → ' + target.value;
    const changes = data.rows.filter(row => row.action === 'create' || row.action === 'update');
    const fresh = changes.filter(row => row.action === 'create').length;
    const overlaps = applied ? 0 : changes.filter(row => row.matches?.length).length;
    $('jira-summary').textContent = (applied ? 'Создано ' : 'Новых ') + fresh +
      (applied ? ' · Обновлено ' : ' · Обновлений ') + (changes.length - fresh) +
      ' · Пропущено ' + (data.rows.length - changes.length);
    $('jira-lines').replaceChildren(...data.rows.map(row => {
      const open = applied || ['update', 'unchanged'].includes(row.action);
      const label = applied && row.action === 'create' ? 'Создана' :
        applied && row.action === 'update' ? 'Обновлено' : labels[row.action];
      const task = open && !['duplicate','deleted'].includes(row.action)
        ? h('a', { href: '?project=' + encodeURIComponent(target.value) + '&task=' + row.id, text:'#' + row.id,
          title: 'Открыть задачу в новой вкладке', target: '_blank', rel: 'noopener noreferrer' })
        : h('span', { text:'—' });
      return h('div', { class:'jira-line', 'data-action':row.action },
        h('div', {}, h('strong', { text:row.key }), ' ', row.summary || '',
          row.status ? h('small',{ text: 'Jira · ' + row.status }) : null,
          !applied && row.matches?.length ? h('small', { class: 'jira-overlap',
            text: 'Уже есть в ' + row.matches.map(m => '«' + m.project + '» (#' + m.id + ')').join(', ') }) : null),
        h('span', { text: label }), task);
    }));
    $('jira-safety').hidden = applied || !changes.length;
    const warning = overlaps
      ? (overlaps === 1 ? 'Задача уже есть в другом проекте. В «' + target.value + '» появится отдельная карточка.'
        : 'Задач в других проектах — ' + overlaps + '. В «' + target.value + '» появятся отдельные карточки.')
      : data.journal_warning;
    $('jira-warning').hidden = !warning;
    $('jira-warning').textContent = warning || '';
    $('jira-lines').scrollTop = 0;
    availableIds = [...new Set(data.rows.filter(row => !['duplicate','deleted'].includes(row.action))
      .map(row => row.id).filter(id => Number.isSafeInteger(id) && id > 0))];
    submit.textContent = !applied && changes.length ? 'Подтвердить перенос'
      : availableIds.length > 1 ? 'Показать задачи (' + availableIds.length + ')'
      : availableIds.length === 1 ? 'Открыть задачу' : 'Открыть проект';
    if (overlaps && changes.length === 1) submit.textContent = 'Создать отдельно';
    back.hidden = applied;
    submit.dataset.step = applied || !changes.length ? 'open' : 'apply';
    dialog.scrollTop = 0;
  }
  function edit() {
    plan = null;
    availableIds = [];
    complete = false;
    $('jira-title').textContent = 'Перенос из Jira';
    $('jira-plan').hidden = true;
    $('jira-fields').hidden = false;
    $('jira-lines').replaceChildren();
    $('jira-summary').textContent = $('jira-destination').textContent = '';
    $('jira-warning').hidden = true;
    issue.hidden = true;
    back.hidden = true;
    submit.textContent = 'Предпросмотр';
    submit.dataset.step = 'preview';
  }
  $('jira-open').onclick = () => {
    form.reset();
    fileError = false;
    pending(false);
    edit();
    workspace.projectOptions(target, 'Выберите проект');
    target.value = workspace.isWorkspace() ? $('workspace-project').value || workspace.selected()?.name || '' : state.project;
    dialog.showModal();
    (target.value ? text : target).focus();
  };
  function pending(value) {
    busy = value;
    for (const control of form.elements) control.disabled = value;
    submit.disabled = value || fileError;
    form.setAttribute('aria-busy',String(value));
  }
  form.onsubmit = async event => {
    event.preventDefault();
    if (busy || fileError) return;
    const step = submit.dataset.step, project = target.value;
    if (step === 'open') {
      const ids = availableIds;
      dialog.close();
      await imported(project, ids);
      return;
    }
    if (!project) { target.focus(); return; }
    if (!text.value.trim()) { fail('Добавьте задачи из файла или вставьте их в поле.'); text.focus(); return; }
    if (new TextEncoder().encode(text.value).length > maxBytes) { fail('За один раз можно перенести до 2 МиБ текста.'); return; }
    const payload = { base_url:site.value.trim(), text:text.value };
    if (step === 'apply') payload.apply = plan.token;
    issue.hidden = true;
    pending(true);
    try {
      const response = await postJson('/api/jira?project=' + encodeURIComponent(project),payload);
      preview(response, step === 'apply');
      if (complete) {
        text.value = file.value = '';
        await imported(project);
      }
    } catch (e) {
      if (step === 'apply') edit();
      fail(e.network ? 'Нет связи. Проверьте предпросмотр перед повторной отправкой.' : e.message);
    } finally { pending(false); }
  };
  back.onclick = () => { edit(); text.focus(); };
  $('jira-close').onclick = () => dialog.close();
  dialog.addEventListener('cancel',e => { if (busy) e.preventDefault(); });
  dialog.addEventListener('close', () => {
    fileRead++;
    form.reset();
    edit();
    $('jira-filename').textContent = fileLabel;
    drop.classList.remove('drag-over');
  });
  async function read(files) {
    if (busy || !files.length) return;
    const token = ++fileRead, input = files[0], count = files.length;
    issue.hidden = true;
    // Keep an existing draft visible, but never silently submit it as the new file.
    fileError = true;
    submit.disabled = true;
    file.value = '';
    $('jira-filename').textContent = fileLabel;
    if (count !== 1 || input.size > maxBytes) {
      fail('Выберите один файл до 2 МиБ или измените текст в поле.');
      return;
    }
    pending(true);
    try {
      const data = await input.arrayBuffer();
      if (token !== fileRead) return;
      text.value = new TextDecoder('utf-8', { fatal:true }).decode(data);
      $('jira-filename').textContent = input.name;
      fileError = false;
    } catch {
      fail('Не удалось прочитать файл. Выберите файл в UTF-8 или измените текст в поле.');
    } finally { pending(false); }
  }
  file.onchange = () => read(file.files);
  text.oninput = () => {
    fileError = false;
    submit.disabled = busy;
    issue.hidden = true;
    $('jira-filename').textContent = fileLabel;
    file.value = '';
  };
  drop.ondragover = event => { event.preventDefault(); drop.classList.add('drag-over'); };
  drop.ondragleave = () => drop.classList.remove('drag-over');
  drop.ondrop = event => { event.preventDefault(); drop.classList.remove('drag-over'); read(event.dataTransfer.files); };
  return { source };
};
