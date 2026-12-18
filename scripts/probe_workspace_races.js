// Playwright. A local fixture needs a primary and a second project, both with #1.
// Only reads reach the server. Each POST is held until the test supplies a response.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local TaskCraft fixture');
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const read = async path => (await page.request.get(origin + path)).json();
  const workspace = await read('/api/workspace?tasks=1');
  const usable = workspace.projects.filter(p => !p.unavailable && p.tasks?.some(t => t.id === 1));
  const a = usable.find(p => p.primary)?.name, b = usable.find(p => !p.primary)?.name;
  check(a && b, 'Need #1 in the primary and a different project');
  const snapshot = await read('/api/tasks?project=' + encodeURIComponent(a) + '&attention=1');
  const base = snapshot.tasks.find(t => t.id === 1);
  const nextId = snapshot.tasks.reduce((n, t) => Math.max(n, t.id + 1), 1);
  const path = name => origin + '/?view=workspace&project=' + encodeURIComponent(name);
  const context = await page.context().browser().newContext();
  const p = await context.newPage();
  p.setDefaultTimeout(8000);
  const errors = [], holds = new Set();
  p.on('pageerror', e => errors.push(e.message));
  const form = p.locator('#form-root'), subject = p.locator('#form-subject');
  const submit = p.locator('#form-submit'), target = p.locator('#form-target');
  const parent = p.locator('#form-parent'), error = p.locator('#form-error');
  const first = p.locator('#board .card[data-id="1"]');
  const marker = 'probe-workspace-' + Date.now();

  // Arm the route before the click. Release individual responses out of order.
  async function hold(matches, action) {
    let send;
    const reply = new Promise(resolve => { send = resolve; });
    const gate = { matches, reply, send, claimed: false };
    holds.add(gate);
    const [request] = await Promise.all([p.waitForRequest(matches), action()]);
    return {
      request,
      async respond(status, json) {
        const received = p.waitForResponse(r => r.request() === request);
        send({ status, json });
        await (await received).json();
        // Let the fetch continuation, form cleanup and focus changes run.
        await p.evaluate(() => new Promise(resolve =>
          requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
      },
    };
  }
  const holdRead = action => hold(r => {
    const url = new URL(r.url());
    return r.method() === 'GET' && url.pathname === '/api/tasks' && url.searchParams.get('project') === a;
  }, action);
  async function draft(project, text) {
    await p.locator('#new-task-btn').click();
    await target.selectOption(project);
    await parent.selectOption('1');
    await p.locator('#form-description').fill('Description ' + text);
    await subject.fill(text);
    check(await submit.isEnabled(), 'Reopened form is still disabled');
  }
  async function sendDraft(project, text) {
    const post = await hold(r => r.method() === 'POST' && new URL(r.url()).pathname === '/api/tasks'
      && r.postDataJSON().subject === text, () => submit.click());
    const body = post.request.postDataJSON();
    check(body.project === project && body.parent === 1, 'Wrong project or parent in POST');
    check(await submit.isDisabled() && await subject.isDisabled() && await target.isDisabled(),
      'Submitted draft can still be changed');
    return post;
  }
  async function intact(text, busy = false) {
    check(await form.isVisible() && await p.locator('#drawer-root').isHidden(), 'Late response closed the draft');
    check(await subject.inputValue() === text && await target.inputValue() === b && await parent.inputValue() === '1'
      && await p.locator('#form-description').inputValue() === 'Description ' + text, 'Draft or destination changed');
    check(await error.isHidden(), 'Error from the previous request leaked into this draft');
    check(await submit.isDisabled() === busy, 'Old request changed the submit state');
    if (!busy) check(await subject.evaluate(n => n === document.activeElement), 'Lost focus in the new draft');
  }
  async function escape() {
    await p.keyboard.press('Escape');
    await form.waitFor({ state: 'hidden' });
  }
  const created = post => ({ ...base, ...post.request.postDataJSON(), id: nextId, status: 'backlog', owner: null });
  try {
    await p.route('**/*', async route => {
      const request = route.request(), url = new URL(request.url());
      const gate = [...holds].find(h => !h.claimed && h.matches(request));
      if (gate && url.origin === origin) {
        gate.claimed = true;
        const response = await gate.reply;
        holds.delete(gate);
        return response ? route.fulfill(response) : route.abort();
      }
      if (url.origin === origin && request.method() === 'GET') return route.continue();
      errors.push('Unexpected request ' + request.method() + ' ' + url.pathname);
      return route.abort();
    });

    // Both a shared link and a just-created card can be waiting for a task GET.
    const link = await holdRead(() => p.goto(path(a) + '&task=1', { waitUntil: 'domcontentloaded' }));
    await draft(b, marker + '-link');
    await link.respond(200, snapshot);
    await first.waitFor({ state: 'attached' });
    await intact(marker + '-link');
    check(!new URL(p.url()).searchParams.has('task'), 'Cancelled task link remains in the URL');
    await escape();

    await draft(a, marker + '-created');
    const create = await sendDraft(a, marker + '-created');
    const task = created(create);
    const refresh = await holdRead(() => create.respond(200, task));
    await draft(b, marker + '-next');
    await refresh.respond(200, { ...snapshot, tasks: [...snapshot.tasks, task] });
    await p.locator('#board .card[data-id="' + nextId + '"]').waitFor({ state: 'attached' });
    await intact(marker + '-next');
    await escape();

    for (const status of [200, 409]) {
      await p.goto(path(b));
      await p.locator('#workspace-results button.task-line').first().waitFor();
      const old = marker + '-old-' + status, fresh = marker + '-fresh-' + status;
      await draft(a, old);
      const previous = await sendDraft(a, old);
      await escape();
      await draft(b, fresh);
      // Old finally must not unlock an unrelated in-flight POST.
      const current = status === 200 ? await sendDraft(b, fresh) : null;
      await previous.respond(status, current ? created(previous) : { error: 'Old rejection' });
      await intact(fresh, !!current);
      check(await p.locator('#selector-name').textContent() === b, 'Late POST switched projects');
      if (current) {
        await current.respond(409, { error: 'Current rejection' });
        await error.waitFor();
        check(await error.textContent() === 'Current rejection' && await submit.isEnabled()
          && await subject.isEnabled() && await subject.inputValue() === fresh, 'Cannot retry the current draft');
      }
      await escape();
    }
    check(!errors.length, errors.join('\n'));
    return 'Workspace races OK: task links, delayed refresh, late success and rejection, retry';
  } finally {
    for (const gate of holds) gate.send(null);
    await context.close();
  }
}
