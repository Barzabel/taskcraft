// Playwright MCP on an isolated /?project=coordination-probe&view=team, statistics closed.
async (page) => {
  const url = new URL(page.url());
  if (url.hostname !== '127.0.0.1' || url.searchParams.get('project') !== 'coordination-probe')
    throw Error('Open the temporary coordination fixture');
  const stats = page.locator('#stats-content');
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const as_of = '2026-01-01T00:01:00Z';
  const launch = {
    agent: 'dev', model: 'offline', work_type: 'development', attempts: 1, completed: 1,
    busy_seconds: 60, effort_seconds: 60, reviewed: 0, accepted: 0, passed: 0, failed: 0,
    active: 0, expired: 0, resumed: 0, handoffs: 0, released: 0, unmetered_attempts: 0,
    calls: 1, failed_calls: 0, priced_calls: 0, token_calls: 0, fully_reported: {},
  };
  const counts = { provider_requests: 6, classifier_requests: 3 };
  const full = { ...launch, ...counts, calls_with_provider_requests: 1,
    calls_with_classifier_requests: 1, fully_reported: counts };
  const zero = { ...full, agent: 'test', model: 'zero', provider_requests: 0, classifier_requests: null,
    calls_with_classifier_requests: 0, fully_reported: { provider_requests: 0 } };
  const legacy = { ...launch, agent: 'old', model: 'old' };
  const totals = { ...launch, ...counts, calls: 3, attempts: 3, completed: 3,
    calls_with_provider_requests: 2, calls_with_classifier_requests: 1 };
  const agents = [full, zero, legacy];
  const sample = { as_of, totals, agents, models: agents, review_pairs: [], budget: {}, builds: [] };
  const timeline = { totals, entries: agents.map((row, i) => ({
    id: i + 1, agent: row.agent, work_type: row.work_type, attempt: 1, state: 'completed',
    started_at: '2026-01-01T00:00:00Z', until: as_of,
    observed: { calls: { count: 1, ...row.fully_reported } },
  })) };
  const routes = ['**/api/team?*stats=1', '**/api/team?*timeline=1'];
  const handlers = [sample, timeline].map(json => route => route.fulfill({ json }));
  const viewport = page.viewportSize();
  try {
    for (const [i, route] of routes.entries()) await page.route(route, handlers[i]);
    await page.locator('#team-stats').click();
    const summary = stats.locator('.metric-strip + .metric-hint');
    await summary.waitFor({ timeout: 5000 });
    check((await stats.locator('.metric-strip').textContent()).includes('Время попыток'), 'Clock label');
    check(await summary.textContent() === 'Запросы к провайдеру 6 (частично, учтено запусков 2 из 3)' +
      ' · из них у классификатора 3 (частично, учтено запусков 1 из 3)', 'Incorrect coverage');
    await stats.locator('.metric-row summary').first().click();
    await stats.locator('.metric-timeline summary').click();
    await stats.locator('.timeline-list li').first().waitFor({ timeout: 5000 });
    for (const selector of ['.metric-row', '.model-usage', '.timeline-list li']) {
      const rows = await stats.locator(selector).allTextContents();
      check(rows[0].includes('Запросы к провайдеру 6 · из них у классификатора 3'), selector + ' subset');
      check(rows[1].includes('Запросы к провайдеру 0 · из них у классификатора —'), selector + ' zero');
      check(!rows[2].includes('Запросы к провайдеру 0'), selector + ' missing data');
    }
    for (const width of [1366, 390, 320]) {
      await page.setViewportSize({ width, height: 780 });
      check(await stats.evaluate(el => el.scrollWidth <= el.clientWidth + 1), 'Overflow at ' + width);
    }
    return 'Request counts OK';
  } finally {
    for (const [i, route] of routes.entries()) await page.unroute(route, handlers[i]);
    if (viewport) await page.setViewportSize(viewport);
  }
}
