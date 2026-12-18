// Playwright. Only static GETs reach the local board. All projects and decisions are synthetic.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local TaskCraft board');
  const a = 'Редакция + планы', b = 'Витрина', now = '2026-01-02T12:00:00Z';
  const question = 'Подтвердить оплату?', home = { view: 'workspace' };
  const selected = { ...home, filter_project: a };
  const boards = new Map([a, b].map(project => [project, {
    project, id: 1, subject: project === a ? 'Согласовать выпуск' : 'Проверить оплату',
    status: 'pending', priority: 'medium', work_type: 'general', owner: null, blocked_by: [], blocks: [],
    description: '', result: '', human_accepted: false, attachments: [], created_at: now, updated_at: now,
  }]));
  for (const width of [1280, 320]) {
    const ctx = await page.context().browser().newContext({ viewport: { width, height: 812 } });
    const p = await ctx.newPage();
    p.setDefaultTimeout(8000);
    const check = (ok, message) => { if (!ok) throw Error(width + 'px: ' + message); };
    const errors = [];
    p.on('pageerror', e => errors.push(e.message));
    let missing = false;
    function catalog(withTasks) {
      const projects = (missing ? [b] : [b, a]).map(name => {
        const { id, subject, status, owner, priority, updated_at } = boards.get(name);
        return { name, primary: name === b, created_at: now, latest_at: now, unavailable: false,
          task_count: 1, open_count: 1, blocked_count: 0, inbox_count: name === b ? 1 : 0,
          tasks: withTasks ? [{ id, subject, status, owner, priority, updated_at }] : undefined };
      });
      return { primary: b, projects };
    }
    const filter = p.locator('#workspace-project'), search = p.locator('#workspace-filter');
    const rows = p.locator('#workspace-results button.task-line:visible'), drawer = p.locator('#drawer-root');
    const add = p.locator('#new-task-btn'), jira = p.locator('#jira-open');
    const sync = () => p.locator('#sync').evaluate(button => button.click());
    function address(expected) {
      const url = new URL(p.url());
      check(!url.hash && [...url.searchParams].length === Object.keys(expected).length &&
        Object.entries(expected).every(([key, value]) => url.searchParams.get(key) === value),
        'Unexpected URL parameters or leaked draft: ' + url.search);
    }
    async function overview(name = '') {
      await rows.first().waitFor();
      const keys = await rows.evaluateAll(nodes => nodes.map(n => JSON.parse(n.dataset.row)));
      const expected = name ? [name] : [a, b];
      check(await filter.inputValue() === name && keys.length === expected.length &&
        expected.every(project => keys.some(([source, id]) => source === project && id === 1)),
        'Wrong project or card in the overview ' + JSON.stringify(keys));
      address(name ? { ...home, filter_project: name } : home);
    }
    async function opened(filtered) {
      await drawer.locator('.drawer-subject').filter({ hasText: boards.get(a).subject }).waitFor();
      check(await drawer.locator('.task-origin').textContent() === a, 'Opened the other #1');
      address({ ...(filtered ? selected : home), project: a, task: '1' });
    }
    async function closeTask() {
      await p.keyboard.press('Escape');
      await drawer.waitFor({ state: 'hidden' });
    }
    async function destinations() {
      if (!missing || await add.isEnabled()) {
        await add.click();
        await p.locator('#form-subject').fill('Личный черновик #17');
        const target = await p.locator('#form-target').inputValue();
        check(missing ? target !== b && await p.locator('#form-submit').isDisabled() : target === a,
          'Wrong task destination');
        address(selected);
        await p.locator('#form-cancel').click();
      }
      if (!missing || await jira.isEnabled()) {
        await jira.click();
        await p.locator('#jira-text').fill('PRIVATE-92');
        const target = await p.locator('#jira-project').inputValue();
        check(missing ? target !== b : target === a, 'Wrong Jira destination');
        address(selected);
        await p.locator('#jira-close').click();
      }
    }
    async function unavailable() {
      await p.locator('#workspace-info').filter({ hasText: 'недоступен' }).waitFor();
      check(await filter.inputValue() === a && await filter.evaluate(el => el.selectedOptions[0].disabled)
        && !await rows.count() && await drawer.isHidden(), 'Missing filter revealed neighboring work');
      address(selected);
    }
    try {
      await p.route('**/*', async route => {
        const request = route.request(), url = new URL(request.url()), path = url.pathname;
        const project = url.searchParams.get('project'), task = boards.get(project);
        if (url.origin === origin && request.method() === 'GET') {
          if (!path.startsWith('/api/')) return route.continue();
          if (path === '/api/workspace') return route.fulfill({ json: catalog(url.searchParams.get('tasks') === '1') });
          if (path === '/api/tasks' && task && !(missing && project === a))
            return route.fulfill({ json: { project, tasks: [task], activity: {}, attention: { questions: [], materials: [] } } });
          if (task && path === '/api/tasks/1/comments') return route.fulfill({ json: { comments: [], after_id: 0 } });
          if (path === '/api/decisions' && !project) return route.fulfill({ json: {
            open: [{ project: b, subject: boards.get(b).subject,
              decision: { id: 'q1', task: 1, assignee: 'Редактор', question, choices: [], asked_at: 1767355200 } }],
            materials: [], unavailable: [],
          } });
        }
        errors.push('Unexpected request ' + request.method() + ' ' + path);
        return route.abort();
      });
      await p.goto(origin + '/?view=workspace');
      await overview();
      // Selecting the already-current primary changes the filter even though the board stays the same.
      await filter.selectOption(b);
      await overview(b);
      await filter.selectOption(a);
      await overview(a);
      const saved = p.url();
      await search.fill('Личный запрос #91');
      await p.locator('#workspace-results .list-empty').waitFor();
      address(selected);
      await search.fill('');
      await rows.click();
      await opened(true);
      const savedTask = p.url();
      await p.reload();
      await opened(true);
      await closeTask();
      await overview(a);
      await destinations();

      // The global inbox still includes B even though the list is restricted to A.
      await p.locator('#inbox-nav').click();
      const inbox = p.locator('#process-dialog');
      await inbox.getByText(question, { exact: true }).waitFor();
      address(selected);
      await inbox.getByRole('button', { name: 'Закрыть' }).click();
      await overview(a);
      await p.locator('#workspace-info .open-filtered').click();
      await p.locator('#board .card-subject').filter({ hasText: boards.get(a).subject }).waitFor();
      address({ project: a });

      // A bookmark alone must restore the filter. Old task links never requested a filter.
      await p.goto(saved);
      await overview(a);
      await filter.selectOption('');
      await overview();
      const legacy = origin + '/?view=workspace&project=' + encodeURIComponent(a) + '&task=1';
      for (const link of [legacy, legacy + '&filter_project=' + encodeURIComponent(b)]) {
        await p.goto(link);
        await opened(false);
        await closeTask();
        await overview();
      }

      // Check both a live disappearance and a fresh visit to the same URL while A is missing.
      await p.goto(saved);
      await overview(a);
      missing = true;
      await sync();
      await unavailable();
      await destinations();
      await p.reload();
      await unavailable();
      // Stale #1 in A must not open either the board or the same task number in B.
      await p.goto(savedTask);
      await unavailable();
      await destinations();
      missing = false;
      await sync();
      await overview(a);
      await destinations();
      await filter.selectOption('');
      await overview();
      check(await p.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1), 'Page overflow');
      check(!errors.length, errors.join('\n'));
    } finally {
      await ctx.close();
    }
  }
  return 'Workspace links OK: reload, legacy links, inbox, board, privacy and recovery at 1280 and 320px';
}
