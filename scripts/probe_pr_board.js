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
  let posted;
  const unexpected = [];
  const handler = route => {
    const request = route.request(), url = new URL(request.url());
    if (request.method() === 'GET' && url.origin === start.origin) {
      if (!url.pathname.startsWith('/api/')) return route.continue();
      if (url.pathname === '/api/workspace')
        return route.fulfill({ json: { primary: null, projects: [{ name: project, created_at, primary: false,
          unavailable: false, task_count: 1, open_count: 1, blocked_count: 0, inbox_count: 0, latest_at: created_at }] } });
      if (url.searchParams.get('project') === project) {
        if (url.pathname === '/api/tasks') return route.fulfill({ json: { project, tasks: [task] } });
        if (url.pathname === '/api/tasks/1/comments')
          return route.fulfill({ json: { comments: [], after_id: 0 } });
      }
    }
    if (request.method() === 'POST' && url.origin === start.origin &&
        url.pathname === '/api/tasks/1/pr-watch' && url.searchParams.get('project') === project) {
      posted = request.postDataJSON();
      task.pr_watch.additional.push({ version: 'e', ...posted, changes: [] });
      return route.fulfill({ json: task });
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
    await page.locator('#drawer-close').click();
    await refresh('new-baseline', { ...current, baseline: current.changes.length });
    await refresh('stale-head', { ...current, status: { ...passed, head: 'c'.repeat(40) } });

    const other = 'https://github.com/example/tools/pull/42';
    const info = 'https://github.com/example/docs/pull/42';
    const head = { ...failed, head: 'b'.repeat(40) };
    const updated = { ...recent, id: 'updated-' + Date.now(), url: other, before: failed, after: head };
    const critical = { ...current, version: 'c', url: other, status: head, changes: [updated] };
    const related = { ...original, version: 'd', url: info, relation: 'related', changes: [] };
    task.pr_watch = { ...current, status: merged,
      changes: [{ ...recent, id: 'new-merge-' + Date.now(), after: merged }], additional: [critical, related] };
    await page.locator('#sync').click();
    const specific = banner.filter({ hasText: 'example/tools#42' });
    await specific.waitFor({ timeout: 7000 });
    check(await banner.count() === 2 && (await specific.innerText()).includes('bbbbbbbbbb'), 'PRs with same number');
    await specific.click();
    await watch.locator('.pr-entry').nth(2).waitFor({ timeout: 5000 });
    check((await watch.innerText()).includes('Слито обязательных PR 1 из 2 · связанных 1'), 'Incorrect progress');
    const add = watch.locator(':scope > .pr-config');
    await add.locator('summary').click();
    await add.locator('select').selectOption('related');
    await add.locator('[type=url]').fill('https://github.com/example/extra/pull/42');
    await add.locator('[type=number]').fill('7');
    for (const width of [320, 375, 1366]) {
      await page.setViewportSize({ width, height: 780 });
      for (const el of [watch, add, watch.locator('.pr-entry').nth(1)]) {
        check(await el.evaluate(e => e.clientWidth > 0 && e.scrollWidth <= e.clientWidth + 1), 'Links overflow ' + width);
      }
    }
    await add.getByRole('button', { name: 'Добавить PR' }).click();
    await watch.locator('.pr-entry').nth(3).waitFor({ timeout: 5000 });
    check(posted?.action === 'add' && posted.relation === 'related' && posted.minutes === 7 &&
      posted.url.endsWith('/extra/pull/42') && !('version' in posted), 'Wrong append command');
    await page.locator('#drawer-close').click();
    check(await banner.count() === 1 && (await banner.innerText()).includes('example/project#42'), 'Wrong read cursor');
    await page.reload();
    await banner.first().waitFor({ timeout: 5000 });
    check(await banner.count() === 1 && await specific.count() === 0, 'Unread after reload');
    check(!unexpected.length, 'Unexpected requests: ' + unexpected.join(', '));
    return 'PR notifications OK: 320/375/1366, URL, status, history, error, links, head, cursor';
  } finally {
    await page.unroute('**/*', handler);
    if (viewport) await page.setViewportSize(viewport);
    await page.goto(start.href);
  }
}
