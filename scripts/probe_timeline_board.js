// Playwright MCP. Use an isolated server on the data left by probe_observed.probe().
// Open /?project=coordination-probe&view=team with the statistics dialog closed.
async (page) => {
  const url = new URL(page.url());
  if (url.hostname !== '127.0.0.1' || url.searchParams.get('project') !== 'coordination-probe')
    throw Error('Open the temporary timeline fixture');
  const panel = page.locator('.metric-timeline');
  const select = panel.locator('select');
  const entries = panel.locator('li');
  const button = name => panel.getByRole('button', { name, exact: true });
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const requests = [];
  const count = req => {
    const q = new URL(req.url());
    if (q.pathname === '/api/team' && q.searchParams.has('timeline')) requests.push(q.searchParams);
  };
  page.on('request', count);
  try {
    await page.locator('#team-stats').click();
    await panel.locator('summary').click();
    await panel.getByText(/8–107 из 107.*из них в работе 1/).waitFor({ timeout: 5000 });
    check(await entries.count() === 100 && requests.length === 1, 'Expected one page');
    for (const width of [1366, 390, 320]) {
      await page.setViewportSize({ width, height: 780 });
      check(await page.locator('#stats-content').evaluate(el => el.scrollWidth <= el.clientWidth + 1),
        'Timeline overflow at ' + width);
    }
    await button('Более ранние').click();
    await panel.getByText(/1–7 из 107/).waitFor({ timeout: 5000 });
    check(await entries.count() === 7 && requests.length === 2 && requests[1].has('before') &&
      await entries.locator('b').filter({ hasText: '#3 · watch' }).count() === 1, 'Missing early active attempt');
    await select.selectOption('4');
    await panel.getByText(/3–102 из 102/).waitFor({ timeout: 5000 });
    check(!requests.at(-1).has('before'), 'Carried boundary to another selection');
    await button('Более ранние').click();
    await panel.getByText(/1–2 из 102/).waitFor({ timeout: 5000 });
    check(await entries.count() === 2 && requests.at(-1).get('id') === '4', 'Wrong task selection');
    await button('К последним').click();
    await panel.getByText(/3–102 из 102/).waitFor({ timeout: 5000 });
    // Use a real server conflict for a boundary outside the selected task.
    await page.route('**/api/team?*before=*', route => {
      const stale = new URL(route.request().url());
      stale.searchParams.set('before', '3:o:1');
      return route.continue({ url: stale.href });
    }, { times: 1 });
    await button('Более ранние').click();
    await panel.getByText(/История изменилась/).waitFor({ timeout: 5000 });
    await button('К последним').click();
    await panel.getByText(/3–102 из 102/).waitFor({ timeout: 5000 });
    check(await select.inputValue() === '4' && !requests.at(-1).has('before'), 'Failed to recover');
    return 'Timeline OK: project, task, active count, mobile layout, stale boundary, latest page';
  } finally {
    page.off('request', count);
  }
}
