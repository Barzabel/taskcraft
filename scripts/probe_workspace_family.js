// Playwright on the local sample board. Only static GETs reach the server.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local sample board');
  for (const width of [1280, 375]) {
    const ctx = await page.context().browser().newContext({ viewport: { width, height: 812 } });
    const p = await ctx.newPage();
    p.setDefaultTimeout(8000);
    const check = (ok, message) => { if (!ok) throw Error(width + 'px: ' + message); };
    const errors = [], writes = [];
    p.on('pageerror', e => errors.push(e.message));
    const a = 'Витрина', b = 'Редакция', now = '2026-01-02T12:00:00Z';
    const title = 'Разбор скидки', subject = 'Исправить сумму', description = 'Сверить оплату';
    const foreign = 'Скидка только на доставку', result = 'При цене 100 вывести <итог> 90';
    const alternate = 'Повторный ввод купона запрещён';
    function analysis(project, id, subject, result) {
      return { project, id, subject, result, description: '', status: 'completed', work_type: 'analysis',
        priority: 'medium', owner: null, blocked_by: [], blocks: [], human_accepted: false,
        created_at: now, updated_at: now, attachments: [] };
    }
    // Both #1s have the same subject. The target is beyond the first page of completed work.
    const boards = new Map([
      [a, [analysis(a, 1, title, foreign)]],
      [b, [analysis(b, 1, title, result), analysis(b, 2, 'Разбор купона', alternate),
        ...Array.from({ length: 82 }, (_, i) => analysis(b, i + 3, 'Разбор заказа ' + i, 'Проверено'))]],
    ]);
    function catalog(withTasks) {
      const projects = Array.from(boards, ([name, tasks]) => {
        const item = { name, primary: name === a, created_at: now, latest_at: now, unavailable: false,
          task_count: tasks.length, open_count: tasks.filter(t => t.status !== 'completed').length,
          blocked_count: 0, inbox_count: 0 };
        // The real overview never carries private results or descriptions.
        if (withTasks) item.tasks = tasks.map(({ id, subject, status, owner, priority, updated_at, parent }) =>
          ({ id, subject, status, owner, priority, updated_at, parent }));
        return item;
      });
      return { primary: a, projects };
    }
    const drawer = p.locator('#drawer-root'), form = p.locator('#form-root');
    const parent = p.locator('#form-parent'), preview = p.locator('#form-context');
    const search = p.locator('#workspace-filter'), completed = p.locator('[data-scope=completed]');
    const row = project => p.locator('#workspace-results button.task-line')
      .filter({ has: p.getByText(title, { exact: true }) })
      .filter({ has: p.locator('.line-project').filter({ hasText: project }) });
    const escape = () => p.keyboard.press('Escape');
    async function opened(project, name) {
      await drawer.locator('.drawer-subject').filter({ hasText: name }).waitFor();
      check(await form.isHidden() && await drawer.locator('.task-origin').textContent() === project,
        'Opened the wrong task or left a form active');
      check(await drawer.evaluate(n => n.contains(document.activeElement)), 'Focus escaped the drawer');
    }
    async function read(details, text) {
      await details.locator('summary').waitFor();
      if (!await details.evaluate(d => d.open)) await details.locator('summary').click();
      await details.locator('p').waitFor();
      check(await details.locator('p').textContent() === text, 'Missing or foreign parent result');
    }
    async function add(project, text) {
      await drawer.locator('[data-add-child]').click();
      await form.waitFor();
      check(await drawer.isHidden() && await parent.inputValue() === '1' &&
        await p.locator('#form-target').inputValue() === project, 'Incorrect project or parent');
      await read(preview, text);
      check(!await p.locator('#form-description').inputValue(), 'A result was copied into the new task');
    }
    async function backToRow(project) {
      await escape();
      await drawer.waitFor({ state: 'hidden' });
      check(await row(project).evaluate(n => n === document.activeElement), 'Lost the original row on return');
      check(await search.inputValue() === 'Разбор' && await completed.getAttribute('aria-pressed') === 'true'
        && !await p.locator('#workspace-project').inputValue(), 'Workspace filters changed');
      check(await p.locator('#workspace-scroll').evaluate(el => el.scrollTop > 0), 'List returned to the top');
    }
    try {
      await p.route('**/*', async route => {
        const req = route.request(), url = new URL(req.url()), path = url.pathname;
        const project = url.searchParams.get('project'), tasks = boards.get(project);
        if (url.origin === origin && req.method() === 'GET') {
          if (!path.startsWith('/api/')) return route.continue();
          if (path === '/api/workspace') return route.fulfill({ json: catalog(url.searchParams.get('tasks') === '1') });
          if (path === '/api/tasks' && tasks) return route.fulfill({ json: {
            project, tasks, attention: { questions: [], materials: [] }, activity: {},
          } });
          if (tasks && /^\/api\/tasks\/\d+\/comments$/.test(path))
            return route.fulfill({ json: { comments: [], after_id: 0 } });
        }
        if (url.origin === origin && req.method() === 'POST' && path === '/api/tasks') {
          const body = req.postDataJSON();
          writes.push(body);
          if (writes.length === 1 && body.project === b && body.parent === 1 &&
              body.subject === subject && body.description === description) {
            const child = { ...analysis(b, 85, subject, ''), ...body, status: 'backlog', work_type: 'general' };
            boards.get(b).push(child);
            return route.fulfill({ status: 200, json: child });
          }
          errors.push('Unexpected creation ' + JSON.stringify(body));
          return route.fulfill({ status: 409, json: { error: 'Unexpected task' } });
        }
        errors.push('Unexpected request ' + req.method() + ' ' + path);
        return route.abort();
      });
      await p.goto(origin + '/?view=workspace');
      await completed.click();
      await search.fill('Разбор');
      await p.locator('#workspace-results .more-lines').click();
      await row(a).click();
      await opened(a, title);
      await add(a, foreign);
      // Exercise the real Tab sequence. A hidden project selector, disabled save
      // button or a closed disclosure must never consume the next keystroke.
      await p.locator('#form-close').focus();
      for (const selector of ['#form-subject', '#form-parent', '#form-context summary',
                              '#form-description', '#form-priority', '#form-cancel', '#form-close']) {
        await p.keyboard.press('Tab');
        check(await form.locator(selector).evaluate(el => el === document.activeElement),
          'Unexpected Tab stop instead of ' + selector);
      }
      await p.keyboard.press('Shift+Tab');
      check(await p.locator('#form-cancel').evaluate(el => el === document.activeElement),
        'Shift+Tab escaped the creation form');
      await escape();
      await opened(a, title);
      await backToRow(a);

      await row(b).click();
      await opened(b, title);
      await add(b, result);
      await p.locator('#form-subject').fill(subject);
      await parent.selectOption('2');
      await read(preview, alternate);
      await parent.selectOption('');
      check(await preview.isHidden(), 'Independent task retained a parent preview');
      await parent.selectOption('1');
      await read(preview, result);
      check(await p.locator('#form-subject').inputValue() === subject, 'Changing parent erased the draft');
      await p.locator('#form-cancel').click();
      await opened(b, title);
      check(!writes.length, 'Cancellation wrote a task');

      await add(b, result);
      await p.locator('#form-subject').fill(subject);
      await p.locator('#form-description').fill(description);
      await p.locator('#form-submit').click();
      await opened(b, subject);
      // Creating the child changes the catalog, replacing the original row while the drawer is open.
      await p.locator('#open-total').filter({ hasText: /^1$/ }).waitFor({ state: 'attached' });
      await drawer.getByText('Добавить проверку тестировщиком', { exact: true }).click();
      const expected = drawer.getByLabel('Ожидаемый результат');
      await expected.fill('90');
      await read(drawer.locator('details.parent-result'), result);
      check(await expected.inputValue() === '90', 'Consulting the result erased the expected output');
      await escape();
      await opened(b, title);
      await drawer.locator('.family-link').filter({ hasText: subject }).waitFor();
      await backToRow(b);

      // The global form can switch projects without fetching another detailed board.
      // Its cached #1 belongs to B and must never be shown as the result of A's #1.
      await p.locator('#new-task-btn').click();
      const target = p.locator('#form-target');
      await target.focus();
      await target.selectOption(b);
      await parent.selectOption('1');
      await read(preview, result);
      await target.selectOption(a);
      check(await parent.inputValue() === '' && await preview.isHidden(), 'Changing project kept the parent');
      await parent.focus();
      await parent.selectOption('1');
      check(!(await form.textContent()).includes(result), 'Another project exposed the cached result');
      await escape();
      await form.waitFor({ state: 'hidden' });
      check(await drawer.isHidden(), 'Global creation reused a previous drawer');
      check(writes.length === 1 && boards.get(a).length === 1, 'Wrong number or destination of writes');
      check(await p.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1), 'Page overflow');
      check(!errors.length, errors.join('\n'));
    } finally {
      await ctx.close();
    }
  }
  return 'Workspace family OK: result isolation, parent changes, cancellation, child, return focus at 1280 and 375px';
}
