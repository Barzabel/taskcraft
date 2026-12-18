// Playwright on the local sample board. Only static GETs reach the server.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local sample board');
  for (const width of [1280, 375]) {
    const ctx = await page.context().browser().newContext({ viewport: { width, height: 812 } });
    const p = await ctx.newPage();
    p.setDefaultTimeout(8000);
    const errors = [], writes = [];
    p.on('pageerror', e => errors.push(e.message));
    const check = (ok, message) => { if (!ok) throw Error(width + 'px: ' + message); };
    const a = 'Витрина', b = 'Редакция', c = 'Приложение', now = '2026-01-02T12:00:00Z';
    const draft = 'Проверить публикацию';
    const boards = new Map([a, b, c].map(project => [project, [{
      project, id: 1, subject: 'План ' + project, priority: 'medium', work_type: 'general',
      status: 'backlog', description: '', result: '', owner: null, blocked_by: [], blocks: [],
      created_at: now, updated_at: now, attachments: [], human_accepted: false,
    }]]));
    let availability = 'ready', revision = 0, primary = null;
    function catalog(withTasks) {
      const projects = [];
      for (const [name, tasks] of boards) {
        if (name === b && availability === 'missing') continue;
        const unavailable = name === b && availability === 'unavailable';
        const count = unavailable ? 0 : tasks.length;
        const item = { name, primary: name === primary, created_at: now, latest_at: now, unavailable,
          task_count: count, open_count: count, blocked_count: 0, inbox_count: 0 };
        if (withTasks && !unavailable) item.tasks = tasks.map(({ id, subject, status, owner, priority, updated_at }) =>
          ({ id, subject, status, owner, priority, updated_at }));
        projects.push(item);
      }
      return { primary, projects };
    }
    const name = p.locator('#project-create-name'), reuse = p.locator('#reuse-project');
    const add = p.locator('#reuse-task'), create = p.locator('#project-create-submit');
    async function refresh(next = 'ready') {
      availability = next;
      const token = String(++revision);
      const received = p.waitForResponse(r => r.headers()['x-sample-revision'] === token);
      await p.locator('#sync').evaluate(button => button.click());
      await (await received).json();
      await p.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    }
    async function selected(project, title) {
      check(await reuse.inputValue() === project && await add.isEnabled(), 'Expected destination ' + project);
      check(await name.inputValue() === title && await create.isDisabled(), 'Draft or separate-project guard changed');
    }
    try {
      await p.route('**/*', async route => {
        const req = route.request(), url = new URL(req.url()), path = url.pathname;
        const project = url.searchParams.get('project'), tasks = boards.get(project);
        if (url.origin === origin && req.method() === 'GET') {
          if (!path.startsWith('/api/')) return route.continue();
          if (path === '/api/workspace') return route.fulfill({
            headers: { 'x-sample-revision': String(revision) }, json: catalog(url.searchParams.get('tasks') === '1'),
          });
          if (tasks && path === '/api/tasks') return route.fulfill({ json: {
            project, tasks, attention: { questions: [], materials: [] }, activity: {},
          } });
          if (tasks && /^\/api\/tasks\/\d+\/comments$/.test(path))
            return route.fulfill({ json: { comments: [], after_id: 0 } });
        }
        if (url.origin === origin && req.method() === 'POST' && path === '/api/tasks') {
          const body = req.postDataJSON();
          writes.push(body);
          if (writes.length === 1 && body.project === b && body.subject === draft && availability === 'ready') {
            const task = { ...boards.get(b)[0], ...body, id: 2 };
            boards.get(b).push(task);
            return route.fulfill({ json: task });
          }
        }
        errors.push('Unexpected request ' + req.method() + ' ' + path);
        return route.abort();
      });
      await p.goto(origin + '/?view=workspace');
      await p.locator('#projects-nav').click();
      await p.locator('#catalog-create').click();
      await name.fill(draft);
      check(!await reuse.inputValue() && await add.isDisabled(), 'Unfiltered overview picked a project');
      await reuse.selectOption(b);
      await selected(b, draft);
      await p.locator('#project-create-cancel').click();
      await p.locator('#catalog-create').click();
      check(!await reuse.inputValue() && await add.isDisabled(), 'Canceled choice survived reopening');
      primary = a;
      await refresh();
      check(!await reuse.inputValue() && await add.isDisabled(), 'A new primary hijacked the draft');
      await p.locator('#project-create-cancel').click();
      await p.locator('#catalog-create').click();
      await selected(a, '');
      await p.locator('#project-create-cancel').click();
      await p.locator('#workspace-nav').click();
      await p.locator('#workspace-project').selectOption(b);
      await p.locator('#projects-nav').click();
      await p.locator('#catalog-create').click();
      await selected(b, '');
      await name.fill(a);
      await p.locator('#duplicate-note').waitFor();
      await selected(b, a);
      // Selecting B explicitly must beat both the duplicate name and the primary.
      await reuse.selectOption(c);
      await selected(c, a);
      await reuse.selectOption(b);
      for (let i = 0; i < 2; i++) {
        await refresh();
        await selected(b, a);
      }
      await name.fill(draft);
      await selected(b, draft);
      for (const state of ['unavailable', 'missing']) {
        await refresh(state);
        check(await add.isDisabled() && await name.inputValue() === draft, 'Unsafe fallback when B is ' + state);
        await refresh();
        await selected(b, draft);
      }
      // Recovery must not override a different choice made during the outage.
      await refresh('missing');
      await reuse.selectOption(c);
      await refresh();
      await selected(c, draft);
      await reuse.selectOption(b);
      await add.click();
      await p.locator('#form-root').waitFor();
      check(await p.locator('#form-target').inputValue() === b && await p.locator('#form-subject').inputValue() === draft,
        'Task form lost project or subject');
      check(!writes.length && !errors.length, 'Unexpected write before submission ' + errors.join(', '));
      await p.locator('#form-submit').click();
      await p.locator('#board .card-subject').filter({ hasText: draft }).waitFor({ state: 'attached' });
      check(writes.length === 1 && writes[0].project === b && writes[0].subject === draft, 'Wrong task write');
      check(!errors.length, errors.join(', '));
    } finally {
      await ctx.close();
    }
  }
  return 'Workspace reuse OK: duplicate, refresh, recovery, explicit switch and one task at 1280 and 375px';
}
