// Playwright MCP on the disposable /?project=coordination-probe board. No GitHub client needed.
async (page) => {
  const start = new URL(page.url()), project = 'coordination-probe';
  if (start.hostname !== '127.0.0.1' || start.pathname !== '/' ||
      start.searchParams.get('project') !== project)
    throw Error('Open the isolated coordination fixture');
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const viewport = page.viewportSize(), at = 1797609600;
  const first = 'https://github.com/example/project/pull/41';
  const second = 'https://github.com/example/project/pull/42';
  const passed = { state: 'OPEN', draft: false, review: 'APPROVED', ci: 'PASSED' };
  const merged = { ...passed, state: 'MERGED' };
  const failed = { state: 'OPEN', draft: false, review: 'CHANGES_REQUESTED', ci: 'FAILED' };
  const old = { id: 'merged-41', at, url: first, before: passed, after: merged };
  const recent = { id: 'approved-42', at: at + 60, url: second, before: failed, after: passed };
  const original = { version: 'a', minutes: 2, checked_at: at, next_at: null, claim: null,
    url: first, status: merged, changes: [old], error: null };
  const current = { ...original, version: 'b', checked_at: at + 60, next_at: at + 180,
    url: second, status: passed, changes: [old, recent] };
  const subject = 'Проверить обновление статуса после переключения на ' + 'ReleaseCandidate'.repeat(5);
  const created_at = new Date(at * 1000).toISOString();
  const task = { id: 1, project, subject, description: '', status: 'pending', priority: 'normal',
    work_type: 'development', created_at, updated_at: created_at, blocked_by: [], blocks: [],
    owner: 'initial', pr_watch: original };
  const unexpected = [];
  const handler = route => {
    const request = route.request(), url = new URL(request.url());
    if (request.method() === 'GET' && url.origin === start.origin) {
      if (!url.pathname.startsWith('/api/')) return route.continue();
      if (url.pathname === '/api/projects')
        return route.fulfill({ json: [{ name: project, task_count: 1, created_at }] });
      if (url.searchParams.get('project') === project) {
        if (url.pathname === '/api/tasks') return route.fulfill({ json: { project, tasks: [task] } });
        if (url.pathname === '/api/tasks/1/comments')
          return route.fulfill({ json: { comments: [], after_id: 0 } });
      }
    }
    unexpected.push(request.method() + ' ' + url.pathname);
    return route.abort();
  };
  const panel = page.locator('#pr-updates'), banner = panel.locator('button');
  const card = page.locator('.card[data-id="1"]'), watch = page.locator('.pr-watch');
  // Wait for this specific poll to render before testing absence. Never click the
  // notification itself, which would mark it as read and mask the regression.
  async function refresh(owner, snapshot) {
    task.owner = owner;
    task.pr_watch = snapshot;
    await page.locator('#sync').click();
    await card.getByText(owner, { exact: true }).waitFor({ timeout: 7000 });
    check(await panel.isHidden(), 'Stale PR notification after ' + owner);
  }
  async function history() {
    await watch.locator('details > summary').filter({ hasText: 'История изменений' }).click();
    const link = watch.locator('details a[href="' + first + '"]');
    check(await link.isVisible() && (await watch.innerText()).includes('Слит'), 'Lost PR 41 history');
  }
  await page.route('**/*', handler);
  try {
    await page.setViewportSize({ width: 1366, height: 780 });
    await page.goto(start.origin + '/?project=' + project);
    await banner.waitFor({ timeout: 5000 });
    const label = await banner.innerText();
    check(label.includes(subject) && label.includes('Слит') && label.includes('CI прошёл'), 'Current PR missing');
    for (const width of [320, 375, 1366]) {
      await page.setViewportSize({ width, height: 780 });
      for (const el of [page.locator('html'), panel, banner]) {
        const [scroll, client] = await el.evaluate(node => [node.scrollWidth, node.clientWidth]);
        check(client > 0 && scroll <= client + 1, 'PR overflow at ' + width + ': ' + scroll + '/' + client);
      }
    }
    await refresh('switched', { ...current, status: failed, changes: [old] });
    await card.locator('.card-subject').click();
    await watch.locator('a[href="' + second + '"]').waitFor({ timeout: 5000 });
    const details = await watch.innerText();
    check(['Открыт', 'Запрошены изменения', 'CI не прошёл'].every(s => details.includes(s)), 'Wrong PR 42 state');
    await history();
    await page.locator('#drawer-close').click();
    await refresh('url', { ...original, url: second });
    await refresh('reset', { ...current, status: null, checked_at: null });
    for (const [field, value] of Object.entries({ state: 'CLOSED', draft: true, review: '', ci: 'FAILED' }))
      await refresh(field, { ...current, status: { ...passed, [field]: value } });

    task.pr_watch = current;
    await page.locator('#sync').click();
    await banner.filter({ hasText: 'Одобрен' }).waitFor({ timeout: 7000 });
    const error = 'Не удалось получить состояние PR';
    await refresh('failed', { ...current, error, checked_at: at + 180 });
    await card.locator('.card-subject').click();
    await watch.getByText(error).waitFor({ timeout: 5000 });
    const saved = await watch.innerText();
    check(saved.includes('Предыдущий статус') && saved.includes('Одобрен'), 'Missing saved status warning');
    await history();
    check(!unexpected.length, 'Unexpected requests: ' + unexpected.join(', '));
    return 'PR notifications OK: 320/375/1366, URL, status, history, error';
  } finally {
    await page.unroute('**/*', handler);
    if (viewport) await page.setViewportSize(viewport);
    await page.goto(start.href);
  }
}
