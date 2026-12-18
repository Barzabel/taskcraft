'use strict';
// A person can work directly on an ordinary card. The store rechecks eligibility under its project lock.

window.TaskCraftPersonal = function ({ $, h, state, postJson, refreshTasks, schedule, selectStage, waitingFor, openDrawer }) {
  const dialog = $('finish-dialog');
  const input = $('finish-result');
  const error = $('finish-error');
  const busy = new Set();
  const labels = { take: 'Взять себе', finish: 'Завершить', reopen: 'Вернуть в работу' };
  function action(t) {
    if ((t.work_type && t.work_type !== 'general') || t.workflow || t.reviewer || t.pr_watch ||
      t.claimed_by || t.claimed_at || t.lease_until || t.activity?.managed || t.activity?.latest || t.activity?.offer ||
      waitingFor(t).length || state.processAttention.questions.some(q => q.task === t.id) ||
      state.processAttention.materials.some(m => m.task === t.id)) return '';
    if (t.owner === 'Я') {
      if (t.status === 'in_progress') return 'finish';
      if (t.status === 'completed') return 'reopen';
      if (t.status === 'pending' && t.recurring_from && !t.result) return 'take';
    }
    return !t.owner && ['backlog','pending'].includes(t.status) ? 'take' : '';
  }
  async function submit(t, what, btn, message, result, follow = false) {
    const key = JSON.stringify([t.project,t.id]);
    if (busy.has(key)) return;
    if (state.project !== t.project || !state.projects.some(p => p.name === t.project && !p.unavailable)) {
      message.textContent = 'Проект сейчас недоступен. Проверьте проект перед повтором.';
      message.hidden = false;
      return;
    }
    busy.add(key);
    message.hidden = true;
    btn.disabled = true;
    btn.setAttribute('aria-busy','true');
    try {
      await postJson('/api/tasks/' + t.id + '/personal?project=' + encodeURIComponent(t.project), {
        action: what, expected_status: t.status, expected_owner: t.owner ?? null,
        expected_updated_at: t.updated_at, expected_result: t.result || '', result,
      });
      if (what === 'finish') dialog.close();
      if (state.project === t.project) {
        if (state.stage) selectStage('');
        await refreshTasks();
        // The card may have moved an entire screen to the right. Continue only
        // if the person is still on this board and has not started another action.
        if (follow && state.project === t.project && state.view === 'board' && btn.isConnected &&
            (document.activeElement === document.body || document.activeElement === btn) &&
            !document.querySelector('.drawer-root:not([hidden]), dialog[open]') &&
            state.byId.get(t.id)?.owner === 'Я' && !$('board-wrap').hidden) {
          openDrawer(t.id);
          $('personal-action')?.focus();
        }
        schedule(0);
      }
    } catch (e) {
      message.textContent = e.network ? 'Нет связи. Проверьте карточку перед повтором.' : e.message;
      message.hidden = false;
      if (e.status === 409) schedule(0);
    } finally {
      busy.delete(key);
      btn.disabled = false;
      btn.removeAttribute('aria-busy');
    }
  }
  function finish(t) {
    // Capture the version shown to the person. A poll cannot change the
    // target, reset the draft, or silently authorize a newer revision.
    $('finish-task').textContent = t.project + ' · #' + t.id + ' ' + t.subject;
    input.value = t.result || '';
    error.hidden = true;
    $('finish-form').onsubmit = async event => {
      event.preventDefault();
      input.readOnly = true;
      $('finish-cancel').disabled = true;
      await submit(t,'finish',$('finish-save'),error,input.value);
      input.readOnly = false;
      $('finish-cancel').disabled = false;
    };
    dialog.showModal();
    input.focus();
  }
  $('finish-cancel').onclick = () => dialog.close();
  dialog.addEventListener('cancel', e => { if ($('finish-save').disabled) e.preventDefault(); });
  dialog.addEventListener('close', () => { input.value = ''; $('finish-form').onsubmit = null; });
  function panel(t) {
    const what = action(t);
    if (!what) return null;
    const btn = h('button', { type:'button', id:'personal-action', class: 'btn ' + (what === 'reopen' ? 'btn-quiet' : 'btn-primary'), text:labels[what] });
    const issue = h('p',{ class:'form-error', role:'alert', hidden:true });
    btn.onclick = () => what === 'finish' ? finish(t) : submit(t,what,btn,issue);
    const note = { take:'Начать работу самостоятельно', finish:'Можно сохранить итог работы',
      reopen: t.human_accepted ? 'Подтверждение приёмки будет снято' : 'Предыдущий итог сохранится' }[what];
    return h('div',{ class:'personal-panel' }, btn, h('span',{ text:note }),issue);
  }
  function card(t, node) {
    const quick = node.querySelector('.quick-take');
    quick.hidden = action(t) !== 'take';
    quick.onclick = e => {
      e.stopPropagation();
      const follow = !e.detail || matchMedia('(max-width: 620px)').matches;
      submit(t, 'take', quick, node.querySelector('.card-error'), undefined, follow);
    };
  }
  return { action, finish, panel, card };
};
