// Playwright. Only static resources reach the local server. The catalog,
// project creation and task reads belong to this isolated first-run scenario.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local sample board');
  for (const latePost of [false, true]) {
    const width = latePost ? 375 : 1280;
    const ctx = await page.context().browser().newContext({ viewport: { width, height: 812 } });
    const p = await ctx.newPage();
    p.setDefaultTimeout(8000);
    const check = (ok, message) => { if (!ok) throw Error(width + 'px: ' + message); };
    const empty = p.locator('#empty-project-create'), dialog = p.locator('#project-create-root');
    const name = p.locator('#project-create-name'), submit = p.locator('#project-create-submit');
    const primary = p.locator('#first-primary'), separate = p.locator('#separate-project');
    const project = latePost ? 'Первый проект' : 'Проект из другой вкладки';
    const draft = 'Уточнить сроки доставки';
    const now = '2026-01-02T12:00:00Z';
    const task = { project, id: 7, subject: 'Подготовить каталог', description: '', status: 'pending',
      work_type: 'general', priority: 'medium', owner: null, blocked_by: [], blocks: [],
      created_at: now, updated_at: now, result: '', human_accepted: false, attachments: [] };
    const errors = [], posts = [];
    p.on('pageerror', e => errors.push(e.message));
    let published = false, tasksReady = false, releasePost, releaseTasks, preferences, unavailable = false, failedSelection = false;
    const postGate = new Promise(resolve => { releasePost = resolve; });
    const taskGate = new Promise(resolve => { releaseTasks = resolve; });
    function catalog(withTasks) {
      if (!published) return { primary: null, projects: [] };
      if (unavailable) return { primary: project, projects: [{ name: project, primary: true,
        unavailable: true, task_count: 0, open_count: 0, blocked_count: 0, created_at: now }] };
      const tasks = tasksReady && !latePost ? [task] : [];
      const entry = { name: project, created_at: now, primary: true, unavailable: false,
        task_count: tasks.length, open_count: tasks.length, blocked_count: 0, latest_at: tasks.length ? now : null };
      if (withTasks) entry.tasks = tasks;
      if (preferences) return { primary:null, settings_error:preferences, projects:[{ ...entry, primary:false }] };
      if (failedSelection) return { primary:null, projects:[{ ...entry, primary:false }] };
      return { primary: project, projects: [entry] };
    }
    const settle = () => p.evaluate(() => new Promise(resolve =>
      requestAnimationFrame(() => requestAnimationFrame(() => resolve()))));
    async function poll() {
      const next = p.waitForResponse(r => new URL(r.url()).pathname === '/api/workspace');
      // Trigger the regular poll without moving focus out of the dialog.
      await p.locator('#sync').evaluate(button => button.click());
      await (await next).json();
      await settle();
    }
    async function open(text) {
      await empty.click();
      await name.fill(text);
      check(await primary.isVisible() && await primary.isChecked(), 'First project should default to primary');
      check(await submit.isEnabled(), 'Fresh form inherited a disabled submit button');
    }
    async function intact(text) {
      check(await dialog.isVisible() && await name.inputValue() === text, 'Poll or late POST discarded the name');
    }
    async function escape() {
      await p.keyboard.press('Escape');
      await dialog.waitFor({ state: 'hidden' });
      check(await empty.evaluate(button => button === document.activeElement), 'Escape missed the empty-state button');
    }
    try {
      await p.route('**/*', async route => {
        const request = route.request(), url = new URL(request.url());
        if (url.origin === origin && request.method() === 'GET') {
          if (!url.pathname.startsWith('/api/')) return route.continue();
          if (url.pathname === '/api/workspace')
            return route.fulfill({ json: catalog(url.searchParams.get('tasks') === '1') });
          if (url.pathname === '/api/tasks' && published && !unavailable && url.searchParams.get('project') === project) {
            if (!latePost) await taskGate;
            return route.fulfill({ json: { project, tasks: latePost ? [] : [task],
              attention: { questions: [], materials: [] }, activity: {} } });
          }
        }
        if (url.origin === origin && request.method() === 'POST' && url.pathname === '/api/projects') {
          posts.push(request.postDataJSON());
          if (failedSelection) {
            published = true;
            return route.fulfill({ status:201, json:{ name:project, created_at:now, primary_warning:'not_set' } });
          }
          if (latePost && posts.length === 1) {
            await postGate;
            return route.fulfill({ status: 201, json: { name: project, created_at: now } });
          }
        }
        errors.push('Unexpected request ' + request.method() + ' ' + url.pathname);
        return route.abort();
      });
      await p.goto(origin + '/');
      await open(latePost ? project : draft);
      if (!latePost) {
        await primary.uncheck();
        await name.focus();
        for (let i = 0; i < 2; i++) {
          await poll();
          await intact(draft);
          check(!await primary.isChecked() && await name.evaluate(n => n === document.activeElement),
            'Empty catalog reset the checkbox or moved focus');
        }
        await escape();
        await open(draft);
        published = true;
        await poll();
        await intact(draft);
        check(await p.locator('#separate-choice').isVisible() && await primary.isHidden(),
          'First-project controls survived discovery of an existing project');
        check(!await separate.isChecked() && await submit.isDisabled(), 'Separate project needs explicit confirmation');
        await separate.check();
        check(await submit.isEnabled(), 'Confirmation did not enable a separate project');
        await separate.uncheck();
        check(await submit.isDisabled(), 'Revoking confirmation still permits project creation');
        check(!await p.locator('#reuse-project').inputValue() && await p.locator('#reuse-task').isDisabled(),
          'A new primary in another tab silently redirected a draft');
        await p.locator('#reuse-project').selectOption(project);
        // The catalog was empty of tasks. The first task arrives on the delayed project read.
        const reuse = p.locator('#reuse-task');
        const canReuseNow = await reuse.isEnabled();
        if (canReuseNow) await reuse.click();
        tasksReady = true;
        releaseTasks();
        if (!canReuseNow) await reuse.click();
        await p.locator('#form-root').waitFor();
        await p.locator('#form-parent option[value="7"]').waitFor({ state: 'attached' });
        check(await p.locator('#form-subject').inputValue() === draft &&
          await p.locator('#form-target').inputValue() === project, 'Reuse lost the title or selected a wrong project');
        check(await p.locator('#form-parent').inputValue() === '', 'Parent was selected without an explicit choice');
        await p.locator('#form-parent').selectOption('7');
        check(await p.locator('#form-parent').inputValue() === '7', 'Loaded parent cannot be selected');
        // A disconnected data folder must not discard the draft or silently
        // submit it to a new project with the same task number.
        published = false;
        await poll();
        await empty.waitFor();
        check(await p.locator('#form-submit').isDisabled() && await p.locator('#form-unavailable').isVisible(),
          'Missing folder left a live submit');
        published = true;
        await poll();
        check(await p.locator('#form-subject').inputValue() === draft &&
          await p.locator('#form-parent').inputValue() === '7' && await p.locator('#form-submit').isEnabled(),
          'Draft or parent lost when folder returned');
        await p.locator('#form-cancel').click();
        for (const nav of ['projects-nav', 'workspace-nav']) {
          await p.locator('#' + nav).click();
          await p.locator('#workspace-view').waitFor();
          published = false;
          await poll();
          check(await empty.isVisible() && await p.locator('#workspace-view').isHidden(), 'Dead end after ' + nav);
          published = true;
          await poll();
          check(await p.locator('#' + nav).getAttribute('aria-current') === 'page', 'Original view lost after ' + nav);
          await p.locator('#board-nav').click();
          await p.locator('.card[data-id="7"]').waitFor();
        }
        await p.locator('#new-project-btn').click();
        await name.fill(draft);
        published = false;
        await poll();
        await intact(draft);
        check(await primary.isHidden() && await separate.isVisible() && await submit.isDisabled(),
          'Vanished project silently enabled creation of a new primary');
        await escape();
        published = true;
        await poll();
        await p.locator('.card[data-id="7"]').waitFor();
        for (const problem of ['invalid','unreadable']) {
          preferences = problem;
          await poll();
          const warning = p.locator('#banner');
          await warning.waitFor();
          check(await p.locator('#new-project-btn').isDisabled(), 'Bad preferences enabled project creation');
          check((await warning.innerText()).includes('--clear') === (problem === 'invalid'), 'Incorrect recovery action');
          check(await p.locator('.card[data-id="7"]').isVisible(), 'A damaged preference hid the active project');
          await p.locator('#workspace-nav').click();
          await p.locator('#workspace-results button.task-line').waitFor();
          await p.locator('#new-task-btn').click();
          check(!await p.locator('#form-target').inputValue(), 'A hidden primary was selected');
          await p.locator('#form-cancel').click();
          await p.locator('#board-nav').click();
        }
        preferences = null;
        await poll();
        check(await p.locator('#banner').isHidden() && await p.locator('#new-project-btn').isEnabled(), 'Stale preference warning');
        unavailable = true;
        await p.goto(origin + '/?project=' + encodeURIComponent(project) + '&task=7');
        await p.locator('#workspace-results .project-link:disabled').waitFor();
        await poll();
        check(await p.locator('#board-nav').isDisabled() && await p.locator('#drawer-root').isHidden(),
          'Opened an unavailable project');
        unavailable = false;
        await poll();
        await p.locator('#workspace-results .project-link:enabled').click();
        await p.locator('.card[data-id="7"]').waitFor();
      } else {
        await poll();
        await intact(project);
        const [request] = await Promise.all([
          p.waitForRequest(r => r.method() === 'POST' && new URL(r.url()).pathname === '/api/projects'),
          p.keyboard.press('Enter'),
        ]);
        await poll();
        await intact(project);
        check(posts.length === 1 && posts[0].name === project && posts[0].primary === true && !posts[0].separate,
          'Enter should issue exactly one first-project POST');
        check(await submit.isDisabled(), 'Polling re-enabled an in-flight submission');
        await escape();
        await open(draft);
        const response = p.waitForResponse(r => r.request() === request);
        published = true;
        releasePost();
        await (await response).json();
        await settle();
        await intact(draft);
        await poll();
        await intact(draft);
        check(await name.isEnabled() && await submit.isDisabled() && await separate.isVisible(),
          'Late response stole the new form or bypassed separate-project confirmation');
        await p.locator('#project-create-cancel').click();
        published = false;
        failedSelection = true;
        await p.goto(origin + '/');
        await open(project);
        await submit.click();
        const banner = p.locator('#banner');
        await banner.waitFor();
        check((await banner.innerText()).includes('Повторите выбор') && await dialog.isHidden(), 'Lost partial success');
        await poll();
        await p.locator('#workspace-nav').click();
        await p.locator('#new-task-btn').click();
        check(!await p.locator('#form-target').inputValue(), 'A failed primary was selected');
        await p.locator('#form-cancel').click();
        failedSelection = false;
        await poll();
        check(await banner.isHidden(), 'A repaired primary kept its warning');
      }
      check(posts.length === (latePost ? 2 : 0), 'Unexpected project submission count');
      check(!errors.length, errors.join('\n'));
    } finally {
      releaseTasks();
      releasePost();
      await ctx.close();
    }
  }
  return 'First workspace OK: two empty refreshes, focus, concurrent creation, reuse with parent, late POST';
}
