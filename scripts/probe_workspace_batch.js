// Playwright on the local board. Only static GETs reach the server.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local TaskCraft board');
  const a = 'shop', b = 'editorial', now = '2026-01-02T12:00:00Z';
  const site = 'https://work.example.test/Jira', other = 'https://other.example.test/Jira';
  const csv = status => 'Issue key,Summary,Status\nCAT-2,Оплата,' + status +
    '\nCAT-5,Отгрузка,Open\nCAT-2,Оплата,' + status + '\nCAT-4,Снято,Done';
  function task(project, id, subject, key, base_url = site, status = 'pending') {
    return { project, id, subject, priority: 'medium', work_type: 'general', owner: null, status,
      created_at: now, updated_at: now, description: '', result: '', human_accepted: false,
      blocked_by: [], blocks: [], attachments: [],
      jira: key ? { key, base_url, summary: subject, status: 'Open' } : undefined };
  }
  for (const width of [1280, 375, 320]) {
    const ctx = await page.context().browser().newContext({ viewport: { width, height: 812 } });
    const p = await ctx.newPage();
    p.setDefaultTimeout(8000);
    const check = (ok, message) => { if (!ok) throw Error(width + 'px: ' + message); };
    const errors = [], writes = [], previews = [];
    p.on('pageerror', e => errors.push(e.message));
    // Same key on another site, same numbers on another board, and a cross-project copy.
    const payment = task(a, 2, 'Оплата', 'CAT-2');
    const boards = new Map([
      [a, [task(a, 1, 'Оплата', 'CAT-2', other), payment, task(a, 3, 'Посторонняя задача')]],
      [b, [task(b, 1, 'Отгрузка', 'CAT-5'), task(b, 2, 'Статья'), task(b, 5, 'Выпуск')]],
    ]);
    function catalog(withTasks) {
      return { primary: a, projects: Array.from(boards, ([name, tasks]) => ({
        name, primary: name === a, created_at: now, latest_at: now, unavailable: false,
        task_count: tasks.length, open_count: tasks.length, blocked_count: 0, inbox_count: 0,
        tasks: withTasks ? tasks.map(({ id, subject, status, owner, priority, updated_at, jira }) =>
          ({ id, subject, status, owner, priority, updated_at, jira_key: jira?.key, jira_site: jira?.base_url })) : undefined,
      })) };
    }
    function jira(body) {
      const single = body.text === 'CAT-2', status = single ? payment.jira.status : body.text === csv('Done') ? 'Done' : 'Review';
      if (body.base_url !== site || (!single && body.text !== csv(status))) return null;
      const fresh = !boards.get(a).some(t => t.id === 5);
      const rows = [{ line: 2, key: 'CAT-2', id: 2, summary: 'Оплата', status,
        action: payment.jira.status === status ? 'unchanged' : 'update' }];
      if (!single) rows.push(
        { line: 3, key: 'CAT-5', id: 5, summary: 'Отгрузка', status: 'Open', action: fresh ? 'create' : 'unchanged',
          matches: fresh ? [{ project: b, id: 1 }] : [] },
        { line: 4, key: 'CAT-2', id: 2, action: 'duplicate' },
        { line: 5, key: 'CAT-4', id: 4, action: 'deleted' });
      const token = 'sample-' + status;
      if (body.apply === undefined) previews.push(body.text);
      else {
        if (body.apply !== token || body.text !== previews.at(-1) || single ||
            !rows.some(row => ['create', 'update'].includes(row.action))) return null;
        writes.push(body.text);
        payment.jira.status = status;
        if (fresh) boards.get(a).push(task(a, 5, 'Отгрузка', 'CAT-5', site, 'backlog'));
      }
      return { project: a, base_url: site, rows, token };
    }
    const cards = p.locator('#board .card:visible'), rows = p.locator('#list-view button.task-line:visible');
    const dialog = p.locator('#jira-dialog'), submit = p.locator('#jira-submit');
    const batch = p.locator('#jira-batch'), clear = p.locator('#clear-jira-batch');
    const search = p.locator('#board-filter'), drawer = p.locator('#drawer-root');
    const show = submit.filter({ hasText: 'Показать задачи (2)' });
    async function ids(results, expected) {
      const actual = await results.evaluateAll(nodes => nodes.map(n => n.dataset.row
        ? JSON.parse(n.dataset.row)[1] : Number(n.dataset.id)).sort((a, b) => a - b));
      check(JSON.stringify(actual) === JSON.stringify(expected), 'Visible tasks ' + actual + ', expected ' + expected);
    }
    async function preview(text, apply = false) {
      await p.locator('#jira-open').click();
      check(await p.locator('#jira-project').inputValue() === a, 'Wrong import target');
      await p.locator('#jira-site').fill(site);
      await p.locator('#jira-text').fill(text);
      await submit.click();
      await p.locator('#jira-plan').waitFor();
      if (apply) {
        await submit.filter({ hasText: 'Подтвердить перенос' }).click();
        await p.locator('#jira-title').filter({ hasText: 'Перенос завершён' }).waitFor();
      }
    }
    async function showBatch() {
      await show.click();
      await dialog.waitFor({ state: 'hidden' });
      await batch.filter({ hasText: '2 из 2' }).waitFor();
      await clear.waitFor();
      check(await clear.evaluate(btn => {
        const box = btn.getBoundingClientRect();
        return !btn.disabled && btn.tabIndex >= 0 && box.left >= -1 && box.right <= innerWidth + 1
          && document.documentElement.scrollWidth <= innerWidth + 1;
      }), 'Batch controls overflow or cannot be reached');
      await ids(cards, [2, 5]);
    }
    async function switchBoard(project, title) {
      await p.locator('#selector-btn').click();
      await p.locator('#selector-list [role=option]').filter({ hasText: project }).click();
      await cards.locator('.card-subject').filter({ hasText: title }).waitFor();
      check(await batch.isHidden(), 'Jira selection survived a project change');
    }
    try {
      await p.route('**/*', async route => {
        const req = route.request(), url = new URL(req.url()), path = url.pathname;
        const project = url.searchParams.get('project'), tasks = boards.get(project);
        if (url.origin === origin && req.method() === 'GET') {
          if (!path.startsWith('/api/')) return route.continue();
          if (path === '/api/workspace') return route.fulfill({ json: catalog(url.searchParams.get('tasks') === '1') });
          if (path === '/api/tasks' && tasks) return route.fulfill({ json: {
            project, tasks, activity: {}, attention: { questions: [], materials: [] },
          } });
          if (tasks && /^\/api\/tasks\/\d+\/comments$/.test(path))
            return route.fulfill({ json: { comments: [], after_id: 0 } });
        }
        if (url.origin === origin && req.method() === 'POST' && path === '/api/jira' && project === a) {
          const json = jira(req.postDataJSON());
          if (json) return route.fulfill({ json });
        }
        errors.push('Unexpected request ' + req.method() + ' ' + path);
        return route.abort();
      });
      await p.goto(origin + '/?project=' + a);
      await cards.first().waitFor();
      await preview(csv('Review'), true);
      await showBatch();
      await search.fill('CAT-2');
      await ids(cards, [2]);
      check((await batch.innerText()).includes('1 из 2'), 'Search did not update the batch count');
      await search.fill('#3');
      await ids(cards, []);
      check((await batch.innerText()).includes('0 из 2'), 'Empty search lost the batch size');
      await search.fill('');
      await ids(cards, [2, 5]);
      const stage = p.locator('#stage-select');
      if (await stage.isVisible()) {
        await stage.selectOption('pending');
        await ids(cards, [2]);
        await stage.selectOption('');
      }
      await p.locator('#list-mode').click();
      await ids(rows, [2, 5]);
      await search.fill('CAT-2');
      await ids(rows, [2]);
      await search.fill('');
      await rows.filter({ hasText: 'Отгрузка' }).click();
      await drawer.locator('.drawer-subject').filter({ hasText: 'Отгрузка' }).waitFor();
      await p.keyboard.press('Escape');
      await drawer.waitFor({ state: 'hidden' });
      await ids(rows, [2, 5]);

      // Wait for an observable change in the current selection, not a polling interval.
      payment.subject = 'Оплата после обновления';
      payment.updated_at = '2026-01-03T12:00:00Z';
      await p.locator('#sync').evaluate(button => button.click());
      await rows.filter({ hasText: payment.subject }).waitFor();
      await ids(rows, [2, 5]);
      await p.locator('#kanban-mode').click();
      await ids(cards, [2, 5]);
      await clear.click();
      check(await batch.isHidden(), 'Clear left a batch active');
      await ids(cards, [1, 2, 3, 5]);

      // The second import updates #2 and leaves #5 unchanged. Closing must not start a filter.
      await preview(csv('Done'), true);
      await show.waitFor();
      await p.locator('#jira-close').click();
      await dialog.waitFor({ state: 'hidden' });
      check(await batch.isHidden(), 'Closing the result applied a selection');
      await ids(cards, [1, 2, 3, 5]);
      await preview(csv('Done'));
      await showBatch();
      await switchBoard(b, 'Статья');
      await ids(cards, [1, 2, 5]);
      await switchBoard(a, 'Посторонняя задача');
      await ids(cards, [1, 2, 3, 5]);

      await preview('CAT-2');
      await submit.filter({ hasText: 'Открыть задачу' }).click();
      await drawer.locator('.drawer-subject').filter({ hasText: payment.subject }).waitFor();
      check(await batch.isHidden() && await drawer.locator('.jira-source a').getAttribute('href') === site + '/browse/CAT-2',
        'Single task opened a batch or the wrong copy');
      check(previews.length === 4 && writes.length === 2, 'Unexpected number of previews or imports');
      check(!errors.length, errors.join('\n'));
    } finally {
      await ctx.close();
    }
  }
  return 'Jira batch OK: mixed import, close, repeat, filters, poll, project isolation, single task at 1280, 375 and 320px';
}
