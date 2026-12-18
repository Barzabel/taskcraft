// Playwright. Only local static assets are fetched. All tasks and sites are synthetic.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local TaskCraft board');
  const project = 'shop', now = '2026-01-02T12:00:00Z';
  const upper = 'https://work.example.test/Jira', lower = 'https://work.example.test/jira';
    const other = 'https://other.example.test:8443/Jira', invalid = 'https://private@work.example.invalid';
  const tasks = [upper, lower, other, upper, invalid].map((base_url, i) => ({
    project, id: i + 1, subject: i === 2 ? 'ABC-1' : 'Сверить тариф', status: 'pending',
    priority: 'medium', work_type: 'general', owner: null, blocked_by: [], blocks: [],
    description: '', result: '', human_accepted: false, attachments: [], created_at: now, updated_at: now,
    jira: { base_url, key: i === 3 ? 'ABC-10' : i === 4 ? 'ABC-2' : 'ABC-1', summary: 'Сверить тариф', status: 'Open' },
  }));
  const rows = tasks.map(({ id, subject, status, priority, owner, updated_at, jira }) => ({
    id, subject, status, priority, owner, updated_at, jira_key: jira.key,
    jira_site: jira.base_url === invalid ? undefined : jira.base_url,
  }));
  const entry = { name: project, created_at: now, latest_at: now, primary: true, unavailable: false,
    task_count: rows.length, open_count: rows.length, blocked_count: 0 };
  for (const width of [1280, 375]) {
    const ctx = await page.context().browser().newContext({ viewport: { width, height: 812 } });
    const p = await ctx.newPage();
    p.setDefaultTimeout(8000);
    const check = (ok, message) => { if (!ok) throw Error(width + 'px: ' + message); };
    const errors = [];
    let taskReads = 0;
    p.on('pageerror', e => errors.push(e.message));
    const all = p.locator('#workspace-results button.task-line:visible');
    const cards = p.locator('#board .card:visible');
    const list = p.locator('#list-view button.task-line:visible');
    const permalink = 'HTTPS://WORK.EXAMPLE.TEST:443/Jira/browse/abc-1/?token=sample#comment';
    async function filter(input, results, query, expected) {
      await input.fill(query);
      const ids = await results.evaluateAll(nodes => nodes.map(n => n.dataset.row
        ? JSON.parse(n.dataset.row)[1] : Number(n.dataset.id)).sort((a, b) => a - b));
      check(JSON.stringify(ids) === JSON.stringify(expected),
        'Filter ' + query + ' returned ' + ids + ' instead of ' + expected);
    }
    async function verify(input, results) {
      await results.first().waitFor();
      await filter(input, results, 'abc-1', [1, 2, 3]);
      await filter(input, results, lower + '/browse/ABC-1', [2]);
      await filter(input, results, other + '/browse/ABC-1', [3]);
      await filter(input, results, upper + '/browse/ABC-10', [4]);
      await filter(input, results, invalid + '/Jira/browse/ABC-1', []);
      await filter(input, results, upper + '/../Jira/browse/ABC-1', []);
      await filter(input, results, 'http://work.example.test/Jira/browse/ABC-1', []);
      await filter(input, results, permalink, [1]);
      check(!p.url().includes('token=sample'), 'A pasted query leaked into the URL');
      if (results !== cards) {
        const label = results.locator('.jira-site');
        check(await label.isVisible() && await label.textContent() === 'work.example.test/Jira',
          'The list omitted the site or changed the path');
      }
    }
    try {
      await p.route('**/*', async route => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin === origin && request.method() === 'GET') {
          if (!url.pathname.startsWith('/api/')) return route.continue();
          if (url.pathname === '/api/workspace') {
            const data = url.searchParams.get('tasks') === '1' ? { ...entry, tasks: rows } : entry;
            return route.fulfill({ json: { primary: project, projects: [data] } });
          }
          if (url.pathname === '/api/tasks' && url.searchParams.get('project') === project) {
            taskReads++;
            return route.fulfill({ json: { project, tasks, activity: {}, attention: { questions: [], materials: [] } } });
          }
          if (/^\/api\/tasks\/\d+\/comments$/.test(url.pathname))
            return route.fulfill({ json: { comments: [], after_id: 0 } });
        }
        errors.push('Unexpected request ' + request.method() + ' ' + url.pathname);
        return route.abort();
      });
      await p.goto(origin + '/?view=workspace');
      await verify(p.locator('#workspace-filter'), all);
      check(taskReads === 0, 'Workspace search opened a full board');
      await all.click();
      const source = p.locator('#drawer-body .jira-source');
      await source.waitFor();
      check(await source.locator('.jira-site').textContent() === 'work.example.test/Jira'
        && await source.locator('a').getAttribute('href') === upper + '/browse/ABC-1', 'Wrong source in drawer');
      await p.keyboard.press('Escape');
      await source.waitFor({ state: 'hidden' });
      check(await all.count() === 1, 'Closing a drawer lost the search');
      await p.goto(origin + '/?project=' + project);
      const input = p.locator('#board-filter');
      await verify(input, cards);
      await p.locator('#list-mode').click();
      await verify(input, list);
      await filter(input, list, '#5', [5]);
      await list.click();
      await source.waitFor();
      check(await source.locator('a').count() === 0 && !(await source.innerText()).includes('private'),
        'An untrusted source became a link or leaked its login');
      check(!errors.length, errors.join('\n'));
    } finally {
      await ctx.close();
    }
  }
  return 'Workspace Jira sites OK: hosts, paths, exact keys, unsafe sources, 1280px and 375px';
}
