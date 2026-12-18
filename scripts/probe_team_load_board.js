// Playwright MCP. First open the disposable project from probe_team_load.py --board PORT.
async (page) => {
  const url = new URL(page.url());
  const project = 'coordination-probe';
  if (url.hostname !== '127.0.0.1' || url.searchParams.get('project') !== project)
    throw Error('Open the disposable coordination board first');
  const context = await page.context().browser().newContext();
  try {
    const p = await context.newPage();
    p.setDefaultTimeout(6000);
    const errors = [];
    p.on('pageerror', e => errors.push(e.message));
    const check = (value, message) => { if (!value) throw Error(message); };
    const widths = [1320, 780, 390, 320];
    const board = url.origin + '/?project=' + project;
    const drawer = p.locator('#drawer-body');
    const alert = drawer.locator('.team-progress');
    const fits = async selector => {
      for (const width of widths) {
        await p.setViewportSize({width, height: 800});
        const overflows = await p.locator(selector).evaluateAll(nodes =>
          nodes.filter(n => n.scrollWidth > n.clientWidth + 1).map(n => n.className));
        check(!overflows.length, width + 'px overflow ' + overflows.join(', '));
      }
    };
    await p.goto(board);
    await p.locator('[data-key="progress:1"]').waitFor();
    check(await p.locator('[data-key^="progress:"]').count() === 2, 'Unexpected alerts');
    for (const [id, label] of [[2, 'нужна помощь · #1'], [3, 'помогает b']]) {
      const card = p.locator('.card[data-id="' + id + '"]');
      check((await card.innerText()).includes(label), 'Card did not distinguish owner and helper');
    }
    await fits('#attention, .attention-row, .card');
    for (const [id, label] of [[1, 'Одинаковых заметок подряд · 3'], [4, 'Одинаковых отказов на одной ревизии · 2']]) {
      const row = p.locator('[data-key="progress:' + id + '"]');
      await row.press('Enter');
      await alert.waitFor();
      check(await alert.evaluate(e => document.activeElement === e), 'Lost focus');
      check((await alert.innerText()).includes(label), 'Wrong alert');
      if (id === 1) {
        await drawer.locator('.team-history summary').click();
        await drawer.locator('.team-attempt').waitFor();
        check((await drawer.innerText()).includes('<img>'), 'Missing literal evidence');
        check(!await drawer.locator('img').count(), 'Agent note was rendered as HTML');
      } else {
        check((await drawer.innerText()).includes('wrong'), 'Missing verification result');
      }
      await fits('#drawer-body, .team-progress');
      await p.keyboard.press('Escape');
      await drawer.waitFor({state: 'hidden'});
      check(await row.evaluate(e => document.activeElement === e), 'No focus return');
    }
    await p.goto(board + '&view=team');
    const offered = p.locator('article').filter({has: p.locator('[data-team-id="2"]')});
    const text = await offered.innerText();
    check(text.includes('Нужен навык rust') && text.includes('Рекомендуем c'), 'Incorrect recommendation');
    const hint = p.locator('[data-team-focus="offerable-5-6"]');
    check(await hint.innerText() === '#6', 'Ready subtask is missing');
    await fits('.team-layout .find-entry');
    await offered.locator('[data-team-focus="parent-2"]').press('Enter');
    await alert.waitFor();
    await p.keyboard.press('Escape');
    await p.locator('[data-team-focus="agent-c"]').press('Enter');
    await drawer.locator('[aria-label="Предложение подзадачи"]').waitFor();
    check((await drawer.innerText()).includes('с навыком rust'), 'Missing capability');
    await p.goto(board + '&task=3');
    await drawer.locator('.team-history summary').click();
    const record = drawer.locator('.team-attempt');
    check((await record.innerText()).includes('По предложению a · Задача #1'), 'Missing origin');
    await fits('#drawer-body, .team-attempt');
    check(!errors.length, errors.join('\n'));
    return {widths, alerts: 2, recommendation: 'c', helper: 'b', errors};
  } finally {
    await context.close();
  }
}
