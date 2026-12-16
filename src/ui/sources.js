'use strict';
// A selection is local to the search panel. Only an explicit submit attaches it to a task.
window.TaskCraftSources = function ({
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
  saved,
}) {
  const dialog = $('source-dialog'),
    form = $('source-form'),
    target = $('source-target'),
    query = $('source-filter'),
    error = $('source-error'),
    submit = $('source-submit'),
    cancel = $('source-cancel');
  let generation = 0;
  let inputs = [];
  let editing = null;
  let direct = null;
  const fold = (text) => text.toLowerCase().replaceAll('ё', 'е');
  const message = (e) => {
    if (e.network) return 'Нет связи с TaskCraft. Повторите попытку.';
    if (e.status === 404) return 'Одна из задач больше недоступна. Обновите список.';
    if (e.message?.includes('session-bound task'))
      return 'Сейчас задачу выполняет агент. Изменить источники сможет текущий исполнитель.';
    if (e.status === 409 && e.message?.includes('Подборка изменилась'))
      return 'Список источников изменился. Закройте окно и откройте задачу заново.';
    return e.message;
  };
  function reset() {
    generation++;
    if (dialog.open) dialog.close();
    form.reset();
    editing = null;
    direct = null;
    for (const input of inputs) input.dispose();
    inputs = [];
    $('source-inputs').replaceChildren();
    error.hidden = true;
    cancel.disabled = false;
    submit.disabled = false;
  }
  function options(preferred) {
    const term = fold(query.value.trim());
    const tasks = state.tasks
      .filter((task) => !(direct ? direct.id === task.id : selected.has(task.id)) && !task.activity?.managed)
      .filter((task) =>
        term.startsWith('#')
          ? String(task.id).startsWith(term.slice(1))
          : String(task.id) === term || fold(task.subject).includes(term),
      )
      .sort((a, b) => Number(a.status === 'completed') - Number(b.status === 'completed') || b.id - a.id);
    target.replaceChildren(
      h('option', { value: '', text: tasks.length ? 'Выберите задачу' : 'Нет подходящих задач' }),
      ...tasks.map((task) =>
        h('option', {
          value: task.id,
          text: '#' + task.id + ' · ' + task.subject + ' · ' + statusLabel(task),
        }),
      ),
    );
    const match = preferred || (term && tasks.find((t) => '#' + t.id === term || String(t.id) === term)?.id);
    if (match && tasks.some((t) => t.id === match)) target.value = match;
    else if (term && tasks.length === 1) target.value = tasks[0].id;
    submit.disabled = cancel.disabled || !target.value;
  }
  query.oninput = () => options(null);
  target.onchange = () => {
    submit.disabled = cancel.disabled || !target.value;
  };
  cancel.onclick = reset;
  dialog.oncancel = (e) => {
    e.preventDefault();
    if (!cancel.disabled) reset();
  };
  function addInput(id, item) {
    const field = h('input', {
      class: 'input',
      type: 'text',
      maxlength: 256,
      'aria-label': 'Фраза для #' + id,
      placeholder: 'Слова или фраза в кавычках',
    });
    const kind = h(
      'select',
      { class: 'input', 'aria-label': 'Раздел задачи #' + id },
      h('option', { value: '', text: 'Все разделы' }),
      Object.entries(labels).map(([value, text]) => h('option', { value, text })),
    );
    // Keep quoted references intact. An exact #id query just picked the card.
    field.value = item.focus === '#' + id ? '' : item.focus || '';
    kind.value = item.source || '';
    const preview = h('div', { class: 'hit-quote source-preview', 'aria-live': 'polite' });
    const number = h('input', { class: 'input', type: 'number', min: 1, max: Number.MAX_SAFE_INTEGER,
      'aria-label': 'Номер комментария для #' + id, placeholder: 'Номер комментария' });
    number.value = item.comment_id || '';
    const read = () => {
      const comment_id = kind.value === 'comment' && number.value ? Number(number.value) : undefined;
      return { id, focus: comment_id ? '' : field.value.trim(), source: kind.value || undefined, comment_id };
    };
    let change = 0,
      timer;
    function schedule(delay) {
      number.hidden = number.disabled = kind.value !== 'comment';
      field.disabled = !number.hidden && !!number.value;
      field.hidden = field.disabled;
      const current = ++change;
      clearTimeout(timer);
      preview.textContent = 'Ищем фрагмент…';
      timer = setTimeout(async () => {
        const { focus, source, comment_id } = read();
        try {
          const data = await getJson(url('source-preview', { id, focus, ...(source ? { source } : {}),
            ...(comment_id ? { comment_id } : {}) }));
          if (current !== change) return;
          const p = data.passage;
          preview.replaceChildren();
          if (p) {
            preview.append(
              h('span', {
                class: 'hit-origin',
                text: [labels[p.source], p.reference].filter(Boolean).join(' · '),
              }),
              p.text,
            );
          } else if (!data.warnings.length) {
            preview.textContent = 'В задаче пока есть только заголовок.';
          }
          for (const warning of data.warnings)
            preview.append(h('div', { class: 'source-warning', text: warning }));
        } catch (e) {
          if (current === change)
            preview.replaceChildren(h('div', { class: 'source-warning', text: message(e) }));
        }
      }, delay);
    }
    kind.onchange = () => schedule(0);
    field.oninput = () => schedule(280);
    number.oninput = () => schedule(280);
    inputs.push({
      read,
      dispose() {
        change++;
        clearTimeout(timer);
      },
    });
    $('source-inputs').append(
      h(
        'div',
        { class: 'source-input' },
        h('strong', { text: '#' + id + ' · ' + item.subject }),
        direct ? null : h('div', { class: 'source-filters' }, kind, field),
        direct ? null : number,
        preview,
      ),
    );
    schedule(0);
  }
  function open(preferred, edit = null, comment = null) {
    reset();
    direct = comment;
    editing = edit;
    $('source-destination').hidden = target.disabled = !!edit;
    $('source-title').textContent = edit ? 'Изменить источник для #' + preferred : 'Закрепить источники';
    submit.textContent = edit ? 'Сохранить' : 'Закрепить';
    const note = $('source-note');
    note.placeholder =
      !edit && !direct && selected.size > 1 ? 'Общее примечание для всех источников' : 'Примечание для агента';
    if (edit) {
      addInput(edit.item.id, edit.item);
      note.value = edit.item.note || '';
    } else {
      options(preferred);
      if (direct) addInput(direct.id, direct);
      else for (const [id, source] of selected) addInput(id, source);
    }
    dialog.showModal();
    dialog.querySelector('.source-body').scrollTop = 0;
    if (edit) $('source-inputs').querySelector('input:not([hidden])').focus({ preventScroll: true });
    else if (target.value) note.focus({ preventScroll: true });
    else query.focus();
  }
  form.onsubmit = async (e) => {
    e.preventDefault();
    if ((!editing && !target.value) || submit.disabled || cancel.disabled) return;
    const project = state.project;
    const seq = ++generation;
    const edit = editing;
    const fromComment = direct;
    const id = edit ? edit.id : Number(target.value);
    const note = $('source-note').value.trim();
    const add = inputs.map((input) => ({ ...input.read(), note }));
    const payload = edit ? { add, remove: [edit.item.id], revision: edit.revision } : { add };
    submit.disabled = cancel.disabled = true;
    error.hidden = true;
    try {
      const next = await postJson(url('tasks/' + id + '/sources', {}), payload);
      if (project !== state.project || seq !== generation) return;
      reset();
      if (edit) edit.render(next);
      else if (!fromComment) saved();
      await refreshTasks();
      if (!edit && !fromComment && state.project === project && state.view === 'search' && state.byId.has(id))
        openDrawer(id, $('find-query'));
      if (fromComment && state.project === project) fromComment.onSaved(id);
    } catch (e) {
      if (project !== state.project || seq !== generation) return;
      cancel.disabled = false;
      submit.disabled = !edit && !target.value;
      error.hidden = false;
      error.textContent = message(e);
      error.scrollIntoView({ block: 'nearest' });
    }
  };

  function list(task) {
    const root = h('div', { class: 'source-list', hidden: true });
    const project = state.project;
    const live = () => root.isConnected && project === state.project;
    const alert = h('div', { class: 'form-error', role: 'alert', hidden: true });
    const showError = (e) => {
      if (!live()) return;
      root.hidden = alert.hidden = false;
      alert.textContent = message(e);
      root.append(alert);
    };
    function render(data) {
      if (!live()) return;
      root.hidden = data.items.length === 0;
      root.replaceChildren(h('strong', { text: 'Источники для агента · ' + data.items.length }));
      for (const item of data.items) {
        const name = '#' + item.id + ' · ' + (item.subject || 'Источник недоступен');
        const title = button(name, 'hit-title', async () => {
          if (!state.byId.has(item.id)) await refreshTasks();
          if (!live()) return;
          if (!state.byId.has(item.id)) return showError({ status: 404 });
          openDrawer(item.id, title, item.comment_id);
        });
        title.disabled = item.subject == null;
        const edit = button('Изменить', 'btn btn-quiet', () =>
          open(task.id, { id: task.id, item, revision: data.revision, render }),
        );
        edit.setAttribute('aria-label', 'Изменить источник #' + item.id);
        const remove = button('Открепить', 'btn btn-quiet', () => {
          const yes = button('Подтвердить', 'btn btn-quiet', async () => {
            yes.disabled = no.disabled = true;
            try {
              const next = await postJson(url('tasks/' + task.id + '/sources', {}), {
                remove: [item.id],
                revision: data.revision,
              });
              if (!live()) return;
              render(next);
              await refreshTasks();
            } catch (e) {
              if (!live()) return;
              yes.replaceWith(remove);
              no.remove();
              showError(e);
            }
          });
          const no = button('Отмена', 'btn btn-quiet', () => {
            yes.replaceWith(remove);
            no.remove();
            remove.focus();
          });
          remove.replaceWith(yes, no);
          no.focus();
        });
        remove.setAttribute('aria-label', 'Открепить источник #' + item.id);
        const info = [
          item.status ? statusLabel(item) : '',
          labels[item.source],
          item.comment_id ? '№' + item.comment_id : '',
          item.focus ? '«' + item.focus + '»' : '',
          item.note,
        ]
          .filter(Boolean)
          .join(' · ');
        root.append(
          h(
            'div',
            { class: 'source-row' },
            title,
            task.activity?.managed
              ? null
              : h('div', { class: 'source-actions' }, item.subject != null ? edit : null, remove),
            info ? h('span', { class: 'hit-meta', text: info }) : null,
          ),
        );
      }
    }
    getJson(url('sources', { id: task.id }))
      .then(render)
      .catch(showError);
    return root;
  }
  function pinComment(task, number, onSaved) {
    open(null, null, { id: task.id, subject: task.subject, source: 'comment', comment_id: number, onSaved });
  }
  return { list, open, reset, pinComment };
};
