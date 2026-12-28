'use strict';
// Deliberately separate queue polling from the card snapshot. Only an explicit
// action may read Git. Stale replies must not update a different dialog.
window.TaskCraftFocus = function ({ $, h, state, getJson, postJson }) {
  const panel = $('station-panel');
  const dialog = $('continue-dialog');
  const copy = $('continue-copy'), note = $('continue-note'), body = $('continue-body');
  const labels = {
    decision: 'Нужно решение', blocked: 'Блокировка', dependency: 'Ждёт другую задачу',
    review: 'Ревью', testing: 'Проверка', active: 'В работе', pending: 'К выполнению',
    refine: 'Уточнить', backlog: 'В плане',
  };
  const reasons = {
    paused: 'Пауза', queue: 'В очереди', occupied: 'Слот занят', cpu: 'Загружен процессор',
    memory: 'Мало оперативной памяти', commit: 'Мал запас памяти до системного предела',
    work_disk: 'Мало места в рабочей папке', temp_disk: 'Мало места для временных файлов',
    system_disk: 'Мало места на системном диске', measurement: 'Нет данных о ресурсах',
    recovering: 'Повторная проверка ресурсов',
  };
  let busy = false, last = 0, ticket = 0, packet;
  const rank = p => [ ['decision'], ['blocked','dependency'], ['review','testing'], ['active'], ['pending'], ['refine'], ['backlog'] ]
    .findIndex(set => set.includes(p.focus?.kind));
  const order = p => rank(p) < 0 ? 8 : rank(p);
  function paint(value) {
    const running = value.jobs.find(j => j.state === 'running');
    const waiting = value.jobs.filter(j => j.state === 'waiting');
    const name = j => j.project ? j.project + (j.task ? ' · #' + j.task : '') : 'Другое хранилище';
    const title = value.paused ? 'Запуски на паузе' : running ? 'В работе · ' + name(running)
      : waiting.length ? reasons[waiting[0].reason] : value.reason ? reasons[value.reason] : 'Можно запускать';
    const res = value.resources;
    const stats = [res.cpu_percent != null ? 'CPU ' + res.cpu_percent + '%' : '',
      res.ram_mib != null ? 'Свободно ' + (res.ram_mib/1024).toFixed(1).replace('.', ',') + ' ГиБ ОЗУ' : '',
      'В очереди ' + waiting.length].filter(Boolean).join(' · ');
    $('station-title').textContent = title || 'Ожидание запуска';
    $('station-stats').textContent = stats;
    const list = $('station-jobs');
    const jobs = value.paused && running ? [running,...waiting] : waiting;
    list.hidden = !jobs.length;
    list.replaceChildren(...jobs.map(j => h('li', {text: name(j) + ' · ' +
      (j.state === 'running' ? 'уже работает' : reasons[j.reason] || 'ожидание')})));
    const button = $('station-toggle');
    button.disabled = false;
    button.textContent = value.paused ? 'Возобновить запуски' : 'Приостановить запуски';
    button.onclick = () => update(!value.paused);
  }
  async function update(paused) {
    if (busy) return;
    busy = true;
    const button = $('station-toggle');
    const changing = typeof paused === 'boolean';
    button.disabled = true;
    try {
      const current = changing ? await postJson('/api/station', {paused}) : await getJson('/api/station');
      paint(current);
    } catch {
      $('station-title').textContent = 'Не удалось прочитать очередь';
      $('station-stats').textContent = 'Проверьте station.json и права на локальный каталог.';
      $('station-jobs').hidden = true;
      button.disabled = false;
      button.textContent = 'Повторить';
      button.onclick = () => update();
    } finally { busy = false; last = Date.now(); }
  }
  function refresh() {
    panel.hidden = state.view !== 'projects' || !state.projects.length;
    if (!panel.hidden && !document.hidden && Date.now() - last > 2400) update();
  }
  async function open(project, id) {
    const version = ++ticket;
    packet = null;
    $('continue-title').textContent = project + ' · #' + id;
    copy.disabled = true;
    body.textContent = 'Сверяю задачу и рабочую копию…';
    note.textContent = '';
    if (!dialog.open) dialog.showModal();
    try {
      const response = await postJson('/api/brief', {project, id});
      if (ticket !== version || !dialog.open) return;
      if (response.project !== project || response.id !== id || !response.stamp) throw new Error();
      packet = response;
      body.textContent = packet.text;
      copy.disabled = false;
      note.textContent = 'Для текущего сеанса Codex. При копировании снимок проверится ещё раз.';
    } catch (e) {
      if (ticket === version) body.textContent = e.status ? e.message : 'Не удалось подготовить продолжение.';
    }
  }
  $('continue-close').onclick = () => dialog.close();
  dialog.addEventListener('close', () => { ++ticket; packet = null; body.textContent = ''; });
  copy.onclick = async () => {
    if (!packet || copy.disabled) return;
    const {project, id, stamp} = packet;
    const version = ticket;
    copy.disabled = true;
    note.textContent = 'Сверяю снимок…';
    try {
      const result = await postJson('/api/brief', {project, id, expect: stamp});
      if (!dialog.open || ticket !== version || stamp !== result.stamp) return;
      try {
        await navigator.clipboard.writeText(result.text);
        if (ticket === version) note.textContent = 'Скопировано для Codex';
      } catch {
        if (ticket !== version) return;
        const range = document.createRange();
        range.selectNodeContents(body);
        const selection = window.getSelection();
        selection.removeAllRanges();
        selection.addRange(range);
        note.textContent = 'Текст выделен. Скопируйте его вручную.';
      }
      if (ticket === version) copy.disabled = false;
    } catch (e) {
      if (ticket !== version) return;
      packet = null;
      body.textContent = '';
      note.textContent = e.status === 409 ? 'Снимок устарел. Откройте задачу заново.' : 'Сверка не удалась. Откройте задачу заново.';
    }
  };
  function line(p, selectTask) {
    const t = p.focus;
    if (!t || p.unavailable) return null;
    const button = h('button', { type:'button', class:'project-next', 'data-kind': t.kind,
      'aria-label': p.name + ' · #' + t.id + ' ' + t.subject },
      h('span', {class:'next-label', text: labels[t.kind] || 'Задача'}),
      h('span', {class:'next-subject', text:'#' + t.id + ' ' + t.subject}));
    button.onclick = () => selectTask({project:p.name, id:t.id}, button);
    const launch = h('button', {type:'button', class:'link-action continue-task', text:'Для Codex',
      'aria-label':'Подготовить продолжение для Codex · ' + p.name + ' #' + t.id});
    launch.onclick = () => open(p.name, t.id);
    return h('div', {class:'focus-line'}, button, launch);
  }
  return {refresh, line, order, open};
};
