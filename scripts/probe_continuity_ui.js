// Playwright MCP. Open a local server with the temporary fixture from probe_continuity.py.
async (page) => {
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1') throw Error('Use the isolated local fixture');
  const results = [];
  for (const width of [1280, 390, 320]) {
    const context = await page.context().browser().newContext({ viewport: { width, height: 810 } });
    try {
      const p = await context.newPage();
      p.setDefaultTimeout(5000);
      const errors = [];
      const check = (v, message) => { if (!v) throw Error(width + ': ' + message); };
      p.on('pageerror', (e) => errors.push(e.message));
      p.on('request', (r) => { if (r.method() !== 'GET') errors.push(r.method()); });
      await p.goto(origin + '/?project=lab&view=team');
      await p.locator('#team-stats').click();
      const panel = p.locator('#stats[open]');
      const rows = panel.locator('.metric-row');
      await rows.first().waitFor();
      check(await rows.count() === 2, 'developer and tester summaries');
      check((await panel.innerText()).includes('2 из 3 версий'), 'review rate');
      await rows.first().locator('summary').click();
      check((await rows.first().innerText()).includes('Входные токены 160'), 'coverage');
      await panel.locator('#stats-reload').click();
      await p.waitForFunction(() => !document.querySelector('#stats-reload').disabled);
      check(await rows.first().evaluate((el) => el.open), 'refresh kept expanded agent');
      await panel.locator('.team-evidence summary').first().click();
      const text = await panel.innerText();
      check(text.includes('output.bin') && /SHA-256 [a-f0-9]{64}/.test(text), 'build evidence');
      check(!text.includes('[object ') && !text.includes('secret-'), 'rendering and privacy');
      check(await panel.evaluate((el) => {
        const rect = el.getBoundingClientRect();
        const body = el.querySelector('#stats-content');
        return rect.left >= 0 && rect.right <= innerWidth && body.scrollWidth <= body.clientWidth + 1;
      }), 'stats overflows viewport');
      await p.keyboard.press('Escape');
      check(await p.locator('#team-stats').evaluate(el => el === document.activeElement), 'focus return');
      await p.locator('[data-team-id="2"]').click();
      const history = p.locator('.team-history[data-task="2"]');
      await history.locator('summary').first().click();
      await history.locator('.team-evidence summary').first().click();
      check((await history.innerText()).includes('SHA-256'), 'drawer evidence');
      check(!errors.length, errors.join(', '));
      results.push({ width, passed: true });
    } finally {
      await context.close();
    }
  }
  return results;
}
