// Playwright MCP on the isolated /?project=coordination-probe&view=team board.
async (page) => {
  const url = new URL(page.url()), project = 'coordination-probe';
  if (url.hostname !== '127.0.0.1' || url.searchParams.get('project') !== project ||
      url.searchParams.get('view') !== 'team') throw Error('Open the temporary team fixture');
  const agent = (agent, reason, state = 'active') => ({
    agent, state, roles: ['developer'], capabilities: [],
    plan_wait: reason && { reason, task_id: 1, since: '2026-12-18T12:42:54Z' },
  });
  const agents = [
    agent('deps', 'dependencies'), agent('busy', 'busy'), { ...agent('idle', 'idle'), next: { id: 2 } },
    agent('old', 'busy', 'expired'), agent('drain', 'busy', 'draining'), agent('working', 'busy'), agent('free'),
  ];
  const queue = [{ id: 2, claimed_by: 'working', reason: 'working', session_binding: 'current',
    status: 'in_progress', subject: 'Fixture', work_type: 'development', blockers: [] }];
  const path = '**/api/team?project=' + project;
  const handler = route => route.fulfill({ json: { project, agents, queue } });
  const list = page.locator('#team-agents'), viewport = page.viewportSize();
  await page.route(path, handler);
  try {
    await page.reload();
    await list.locator('[data-team-focus="plan-wait-deps"]').waitFor({ timeout: 5000 });
    const rows = await list.locator('.find-entry').allTextContents();
    if (!rows.slice(0, 3).every(s => /Ждёт по плану с \d{2}\.\d{2}\.2026 \d{2}:\d{2}/.test(s)) ||
        !rows[0].includes('У задачи #1 есть незакрытые зависимости') || !rows[1].includes('Задача #1 занята') ||
        !rows[2].includes('Нет подходящих задач') || rows[2].includes('#') ||
        rows.slice(3).some(s => s.includes('Ждёт по плану')) || !rows[6].includes('Нет захваченных задач'))
      throw Error('Incorrect plan wait or stale registration state');
    for (const width of [1366, 320]) {
      await page.setViewportSize({ width, height: 760 });
      if (await list.evaluate(el => el.scrollWidth > el.clientWidth + 1)) throw Error('Overflow at ' + width);
    }
    return 'Plan wait OK';
  } finally {
    await page.unroute(path, handler);
    if (viewport) await page.setViewportSize(viewport);
    await page.reload();
  }
}
