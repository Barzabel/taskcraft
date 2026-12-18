// Playwright. Use the local sample. Every settings write and catalog read is simulated.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local sample board');
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const source = await (await page.request.get(origin + '/api/workspace?tasks=1')).json();
  const usable = source.projects.filter(item => !item.unavailable && item.open_count);
  const a = usable.find(item => item.primary)?.name;
  const [b, c] = usable.filter(item => !item.primary).map(item => item.name);
  check(a && b && c, 'Need three active projects including a primary');
  const ctx = await page.context().browser().newContext();
  const p = await ctx.newPage();
  p.setDefaultTimeout(8000);
  const dialog = p.locator('#primary-dialog'), select = p.locator('#primary-select');
  const save = p.locator('#primary-save'), error = p.locator('#primary-error');
  const errors = [], holds = new Set();
  p.on('pageerror', e => errors.push(e.message));
  const path = origin + '/?view=projects';
  let primary = a, names = [a, b, c];
  const catalog = () => ({
    primary,
    projects: usable.filter(item => names.includes(item.name))
      .map(item => ({ ...item, primary: item.name === primary })),
  });
  const settings = request => new URL(request.url()).pathname === '/api/workspace';
  const frames = () => p.evaluate(() => new Promise(resolve =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
  async function choose(name) {
    await p.locator('#primary-strip button').click();
    check(await select.inputValue() === (primary || names[0]), 'Did not reopen with the current primary');
    await select.selectOption(name);
    check(await save.isEnabled() && await error.isHidden(), 'The new selection is blocked');
  }
  async function close(escape) {
    if (escape) await p.keyboard.press('Escape');
    else await p.locator('#primary-cancel').click();
    await dialog.waitFor({ state: 'hidden' });
  }
  async function submit(name) {
    let send;
    const reply = new Promise(resolve => { send = resolve; });
    const gate = { reply, send, claimed: false };
    holds.add(gate);
    const [request] = await Promise.all([
      p.waitForRequest(r => settings(r) && r.method() === 'POST'),
      save.click(),
    ]);
    const data = request.postDataJSON();
    check(data.primary === name && data.expected === (primary || ''), 'Wrong primary or expected');
    check(await save.isDisabled() && await select.isDisabled(), 'The write is not locked');
    // A second submit event, even without a button click, must not start another POST.
    await p.locator('#primary-form').evaluate(form => form.requestSubmit());
    return async status => {
      if (status) {
        const received = p.waitForResponse(r => r.request() === request);
        send({ status, json: status === 200 ? { ok: true } : { error: 'Rejected' } });
        await (await received).json();
      } else {
        const failed = p.waitForEvent('requestfailed', r => r === request);
        send(null);
        await failed;
      }
      await frames();
    };
  }
  async function refresh(next) {
    names = next;
    const received = p.waitForResponse(r => settings(r.request()) && r.request().method() === 'GET');
    await p.locator('#sync').evaluate(button => button.click());
    await (await received).json();
    await frames();
  }
  const primaryShown = name => p.waitForFunction(value =>
    document.querySelector('#primary-strip .primary-name')?.textContent === value, name);
  try {
    await p.route('**/*', async route => {
      const request = route.request(), url = new URL(request.url());
      if (url.origin === origin && request.method() === 'GET') {
        if (settings(request)) return route.fulfill({ json: catalog() });
        return route.continue();
      }
      if (url.origin === origin && settings(request) && request.method() === 'POST') {
        const gate = [...holds].find(h => !h.claimed);
        if (gate) {
          gate.claimed = true;
          const response = await gate.reply;
          holds.delete(gate);
          return response ? route.fulfill(response) : route.abort();
        }
      }
      errors.push('Unexpected request ' + request.method() + ' ' + url.pathname);
      return route.abort();
    });
    await p.goto(path);
    for (const status of [200, 409, 500]) {
      await choose(b);
      const old = await submit(b);
      await close(status !== 409);
      await choose(c);
      const current = status === 500 ? await submit(c) : null;
      await old(status);
      check(await dialog.isVisible() && await select.inputValue() === c && await error.isHidden(),
        'A late ' + status + ' closed or changed the next dialog');
      check(await save.isDisabled() === !!current && await select.isDisabled() === !!current,
        'A late response changed the next submission lock');
      if (!current) {
        await close(false);
        continue;
      }
      await current(null);
      await error.waitFor();
      check(await save.isEnabled() && await select.isEnabled() && await select.inputValue() === c,
        'Cannot retry after a network error');
      const retry = await submit(c);
      primary = b;
      await retry(409);
      await primaryShown(b);
      check(await dialog.isVisible() && await error.isVisible() && await save.isDisabled(),
        'A conflict did not require a fresh selection');
      await close(true);
    }
    await choose(c);
    const success = await submit(c);
    primary = c;
    await success(200);
    await dialog.waitFor({ state: 'hidden' });
    await primaryShown(c);

    // The target vanishes. A different first project must not replace the selection.
    primary = null;
    names = [b];
    await p.goto(path);
    await choose(b);
    for (const next of [[], [a]]) {
      await refresh(next);
      check(await dialog.isVisible() && await select.inputValue() === b && await error.isVisible()
        && await save.isDisabled(), 'A missing project is still writable or was silently replaced');
      await p.locator('#primary-form').evaluate(form => form.requestSubmit());
    }
    await refresh([b]);
    check(await select.inputValue() === b && await error.isHidden() && await save.isEnabled(),
      'The original project did not recover');
    await close(true);
    check(!errors.length, errors.join('\n'));
    return 'Workspace settings OK: late responses, retry, conflict, missing and restored project';
  } finally {
    for (const gate of holds) gate.send(null);
    await ctx.close();
  }
}
