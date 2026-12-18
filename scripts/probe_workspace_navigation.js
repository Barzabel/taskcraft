// Playwright. A local sample board with three active and eight completed projects.
// Each viewport gets isolated storage. Only GET requests reach the server.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Open the local sample board');
  const source = await (await page.request.get(origin + '/api/workspace?tasks=1')).json();
  const usable = source.projects.filter(p => !p.unavailable);
  const main = usable.find(p => p.primary && p.open_count);
  const others = usable.filter(p => !p.primary && p.open_count).slice(0, 2);
  const history = usable.filter(p => !p.primary && !p.open_count && p.task_count).slice(0, 8);
  if (!main || others.length !== 2 || history.length !== 8) throw Error('Need the three active and eight completed sample projects');
  const [a, b, c] = [main, ...others].map(p => p.name);
  const emptyBoards = Array.from({ length: 20 }, (_, i) => ({
    name: 'Пустая доска ' + (i + 1), created_at: main.created_at, latest_at: null,
    primary: false, unavailable: false, open_count: 0, task_count: 0, blocked_count: 0, inbox_count: 0, tasks: [],
  }));
  for (const width of [1280, 375, 320]) {
    const ctx = await page.context().browser().newContext({ viewport: { width, height: 812 } });
    const p = await ctx.newPage();
    p.setDefaultTimeout(8000);
    const errors = [];
    p.on('pageerror', e => errors.push(e.message));
    const check = (ok, reason) => { if (!ok) throw Error(width + 'px: ' + reason); };
    const combo = p.locator('#selector-btn'), menu = p.locator('#selector-list');
    const filter = p.locator('#workspace-project'), rows = p.locator('#workspace-results button.task-line');
    const press = key => p.keyboard.press(key);
    const saved = () => p.evaluate(() => localStorage.getItem('taskcraft.ui.project'));
    const current = () => p.locator('#selector-name').textContent();
    const boardReady = () => p.locator('#board .card').first().waitFor({ state: 'attached' });
    let order = [a, b, c], blocked = null, resume = null, fullReads = 0;
    let emptyCount = 0, onlyEmpty = false, pending = null, inboxCount = 0, revision = 0;
    function catalog(withTasks) {
      const base = onlyEmpty ? [] : [main, ...others, ...history];
      const projects = base.concat(emptyBoards.slice(0, emptyCount))
        .filter(item => !item.open_count || order.includes(item.name))
        .map(item => {
          const copy = { ...item };
          if (item.open_count) copy.latest_at = '2026-01-0' + (3 - order.indexOf(item.name)) + 'T12:00:00Z';
          if (item.name === pending) copy.inbox_count = inboxCount;
          if (!withTasks) delete copy.tasks;
          return copy;
        });
      return { primary: onlyEmpty ? null : a, projects };
    }
    async function refresh() {
      const token = String(++revision);
      const received = p.waitForResponse(r => r.headers()['x-sample-revision'] === token);
      await p.locator('#sync').evaluate(button => button.click());
      await (await received).json();
      await p.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    }
    async function openBeforeRefresh() {
      blocked = new Promise(resolve => { resume = resolve; });
      await combo.focus();
      await Promise.all([
        p.waitForRequest(r => new URL(r.url()).pathname === '/api/workspace'),
        press('Enter'),
      ]);
      await menu.waitFor();
    }
    async function publish(names) {
      order = names;
      blocked = null;
      resume();
      resume = null;
      await p.waitForFunction(expected => {
        const options = [...document.querySelectorAll('#selector-list [role=option]')];
        return JSON.stringify(options.map(o => o.dataset.name)) === JSON.stringify([...expected, '']);
      }, names);
    }
    async function highlighted(name) {
      const active = await combo.evaluate(button => {
        const list = document.querySelector('#selector-list');
        const highlighted = [...list.querySelectorAll('.is-active')];
        const id = button.getAttribute('aria-activedescendant');
        const node = id && document.getElementById(id);
        const box = list.getBoundingClientRect();
        return {
          focus: document.activeElement === button,
          name: node ? node.dataset.name : null,
          matches: node ? highlighted.length === 1 && highlighted[0] === node : !id && !highlighted.length,
          fits: box.left >= -1 && box.right <= innerWidth + 1 && box.bottom <= innerHeight + 1,
        };
      });
      check(active.focus && active.matches && active.name === name, 'Unexpected keyboard highlight ' + JSON.stringify(active));
      check(active.fits, 'Project menu extends beyond the viewport');
    }
    async function destinations(name) {
      check(await current() === name && await filter.inputValue() === name, 'Project and workspace filter disagree');
      await rows.first().waitFor();
      const names = await rows.evaluateAll(items => items.map(row => JSON.parse(row.dataset.row)[0]));
      check(names.length && names.every(value => value === name), 'Rows from the wrong project');
      check(await saved() === name, 'Manual choice was not remembered');
      await p.locator('#new-task-btn').click();
      check(await p.locator('#form-target').inputValue() === name, 'New task targets the wrong project');
      await press('Escape');
      await p.locator('#jira-open').click();
      check(await p.locator('#jira-project').inputValue() === name, 'Jira targets the wrong project');
      await p.locator('#jira-close').click();
    }
    try {
      await p.route('**/*', async route => {
        const request = route.request(), url = new URL(request.url());
        if (request.method() !== 'GET' || url.origin !== origin) {
          errors.push('Unexpected request ' + request.method() + ' ' + url.pathname);
          return route.abort();
        }
        if (url.pathname === '/api/tasks') fullReads++;
        if (url.pathname !== '/api/workspace') return route.continue();
        if (blocked) await blocked;
        return route.fulfill({
          headers: { 'x-sample-revision': String(revision) }, json: catalog(url.searchParams.get('tasks') === '1'),
        });
      });
      const home = origin + '/?view=workspace&project=' + encodeURIComponent(a);
      await p.goto(home);
      await rows.first().waitFor();
      await refresh();
      check(fullReads === 0, 'Overview polled the entire selected board');
      if (width <= 375) {
        check(await p.locator('.rail-nav').evaluate(n => n.scrollWidth <= n.clientWidth + 1), 'Project tabs clipped');
        check(await filter.evaluate(n => n.clientWidth >= 126), 'Project filter clipped');
        check(await p.locator('#workspace-filter').getAttribute('placeholder') === 'Найти задачу', 'Long mobile hint');
      }
      const row = rows.filter({has:p.locator('.line-project').filter({hasText:b})}).first();
      const key = JSON.parse(await row.getAttribute('data-row'));
      await row.click();
      await p.locator('#drawer-root').waitFor();
      const opened = new URL(p.url()).searchParams;
      check(fullReads === 1 && opened.get('project') === key[0] && Number(opened.get('task')) === key[1],
        'The detail read did not load exactly the clicked project and task');
      await press('Escape');
      await filter.selectOption(a);
      await destinations(a);
      // A filter can be empty even on a busy board. Recovery must keep the target.
      await filter.selectOption(b);
      await p.locator('#workspace-scope [data-scope=completed]').click();
      const empty = p.locator('#workspace-results .list-empty');
      await empty.getByRole('button', { name:'Показать открытые' }).click();
      await p.locator('#only-mine').click();
      await empty.getByRole('button', { name:'Показать всех исполнителей' }).click();
      await p.locator('#workspace-filter').fill('Ничего-похожего-123');
      await empty.getByRole('button', { name:'Сбросить поиск' }).click();
      check(await rows.first().isVisible() && await filter.inputValue() === b &&
        !await p.locator('#workspace-filter').inputValue(), 'Clearing empty filters changed project');
      await filter.selectOption(a);

      // Reorder the same list while B is highlighted. Its previous index now belongs to C.
      await openBeforeRefresh();
      check(await menu.getByRole('option').count() === 4 && (await p.locator('#selector-more').textContent()).includes('(8)'),
        'Completed projects should start collapsed');
      await highlighted(a);
      await press('ArrowDown');
      await highlighted(b);
      await publish([a, c, b]);
      await highlighted(b);
      await press('Enter');
      await boardReady();
      check(await current() === b && await menu.isHidden(), 'Enter selected a neighbor after the refresh');
      await p.locator('#workspace-nav').click();
      await destinations(b);

      // Removing the highlighted project must clear both visual and accessible focus.
      await filter.selectOption(a);
      await rows.first().waitFor();
      await openBeforeRefresh();
      await press('ArrowDown');
      await highlighted(c);
      await publish([a, b]);
      await highlighted(null);
      await press('Enter');
      check(await current() === a && await saved() === a && await filter.isVisible(), 'Enter chose a replacement for a missing project');
      await press('Escape');
      check(await menu.isHidden() && !await combo.getAttribute('aria-activedescendant'), 'Escape left stale focus');

      // Empty means all projects. Navigating to a single board must not pin that filter.
      order = [a, b, c];
      await p.goto(home);
      await rows.first().waitFor();
      check(await filter.inputValue() === '', 'Expected the unfiltered workspace');
      await combo.click();
      await press('End');
      await highlighted('');
      await press('Enter');
      const all = await menu.getByRole('option').evaluateAll(nodes => nodes.map(n => n.dataset.name));
      check(all.length === 11 && new Set(all).size === 11, 'Expanded list lost or duplicated a project');
      const archived = all.at(-1);
      check(history.some(item => item.name === archived), 'Completed projects are not grouped last');
      await press('End');
      await highlighted(archived);
      await press('Enter');
      await boardReady();
      check(await current() === archived, 'Could not open a completed project');
      await combo.click();
      await highlighted(archived);
      check(await menu.locator('[aria-selected=true]').count() === 1 &&
        await menu.locator('[aria-selected=true]').getAttribute('data-name') === archived,
        'Current completed project is missing or duplicated');
      await press('Escape');
      await p.locator('#workspace-nav').click();
      await rows.first().waitFor();
      check(await filter.inputValue() === '', 'All projects was silently narrowed');
      await p.locator('#projects-nav').click();
      const group = p.locator('.project-history');
      const visible = p.locator('#workspace-results > .project-line');
      const search = p.locator('#workspace-filter');
      const grouped = name => filter.locator('optgroup option').evaluateAll((nodes, value) =>
        nodes.some(n => n.value === value), name);
      check(await group.locator('button.project-link').count() === 7 && !await group.evaluate(n => n.open)
        && await visible.getByText(archived, { exact: true }).isVisible(), 'Current project was folded into history');

      pending = history.find(item => item.name !== archived).name;
      emptyCount = emptyBoards.length;
      await refresh();
      check(await visible.count() === 4 && await group.locator('button.project-link').count() === 27
        && await grouped(pending) && await grouped(emptyBoards[0].name), 'Empty boards crowd the catalog or filter');
      for (const name of [pending, emptyBoards[0].name]) {
        await search.fill(name);
        await group.getByText(name, { exact: true }).waitFor();
        await search.fill('');
        check(!await group.evaluate(n => n.open), 'Search permanently expanded the group');
      }

      // Only inbox_count changes. Sorting, task counts, project names and availability stay fixed.
      inboxCount = 2;
      await refresh();
      const attention = visible.filter({ has: p.getByText(pending, { exact: true }) });
      await attention.getByText('Ждут решения 2', { exact: true }).waitFor();
      check(!await grouped(pending) && await group.locator('button.project-link').count() === 26
        && await p.locator('#inbox-count').textContent() === '2', 'Pending decisions stayed hidden');
      await combo.click();
      await highlighted(archived);
      const options = await menu.getByRole('option').evaluateAll(nodes => nodes.map(n => n.dataset.name));
      check(options.length === 6 && options.includes(pending) && options.includes(archived)
        && new Set(options).size === options.length, 'Wrong projects in the collapsed menu');
      await press('Escape');
      await group.locator('summary').click();
      inboxCount = 0;
      await refresh();
      check(await group.evaluate(n => n.open) && await grouped(pending)
        && await group.locator('button.project-link').count() === 27
        && await group.getByText(pending, { exact: true }).isVisible(), 'Lost group state after clearing decisions');
      check(await current() === archived && !await filter.inputValue(), 'A catalog refresh changed the target');
      check(await p.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1), 'Page overflows horizontally');
      await p.goto(origin + '/?project=' + encodeURIComponent(a));
      await boardReady();
      check(await current() === a && await saved() === archived, 'Direct link ignored or changed the saved choice');
      onlyEmpty = true;
      for (emptyCount of [1, 2]) {
        await p.goto(origin + '/?view=projects');
        await visible.first().waitFor();
        check(await visible.count() === emptyCount && !await group.count(), 'An empty starter board was hidden');
      }
      check(!errors.length, errors.join('\n'));
    } finally {
      resume?.();
      await ctx.close();
    }
  }
  return 'Workspace navigation OK: refresh, disappearance, history, task and Jira targets, 1280px, 375px and 320px';
}
