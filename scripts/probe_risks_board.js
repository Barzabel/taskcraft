// Run on the disposable board printed by python scripts/probe_risks.py --board.
async (page) => {
  const start = new URL(page.url());
  if (start.hostname !== '127.0.0.1' || start.searchParams.get('project') !== 'coordination-probe')
    throw Error('Use the isolated risk fixture');
  const original = page.viewportSize();
  const check = (value, why) => { if (!value) throw Error(why); };
  const dialog = page.locator('#brief'), rows = dialog.locator('.brief-row');
  const copy = dialog.locator('#brief-copy'), refresh = dialog.locator('#risk-refresh');
  const wait = async () => dialog.locator('#brief-copy:enabled').waitFor({ timeout: 6000 });
  const calls = [];
  let fail = false, forceShort = false;
  const filter = '**/api/team?*';
  const handler = async route => {
    const url = new URL(route.request().url());
    if (!url.searchParams.has('risk_chars')) return route.continue();
    calls.push(url.searchParams);
    if (fail) return route.fulfill({ status: 503, json: { error: 'Offline' } });
    if (forceShort) {
      url.searchParams.set('risk_chars', '500');
      return route.continue({ url: url.href });
    }
    return route.continue();
  };
  await page.route(filter, handler);
  try {
    await page.setViewportSize({ width: 1280, height: 820 });
    await page.goto(start.origin + '/?project=coordination-probe&view=team');
    await page.locator('#team-risks').click({ timeout: 6000 });
    await wait();
    const body = await dialog.innerText();
    check(body.includes('Editor') && body.includes('Задач с сигналами 5 из 20') &&
      !body.includes('private') && await rows.count() >= 6, 'Wrong evidence');
    check(new URL(page.url()).searchParams.get('view') === 'risks', 'Missing risk address');
    for (const width of [320, 375, 1280]) {
      await page.setViewportSize({ width, height: 740 });
      for (const el of [dialog, dialog.locator('#brief-text'), rows.first()]) {
        check(await el.evaluate(n => n.clientWidth && n.scrollWidth <= n.clientWidth + 1), 'Overflow at ' + width);
      }
    }
    await page.reload();
    await wait();
    check(Number(calls.at(-1).get('risk_since')) > 0 && (await dialog.innerText()).includes('Последние изменения с'),
      'Per-project comparison did not survive a reload');
    forceShort = true;
    await refresh.click();
    await wait();
    check((await dialog.innerText()).includes('Пропущено пунктов'), 'No truncation notice');
    const anchor = calls.at(-1).get('risk_since');
    forceShort = false;
    fail = true;
    await refresh.click();
    await dialog.getByText(/Не удалось собрать сводку/).waitFor({timeout: 6000});
    check(await copy.isDisabled() && await rows.count() === 0, 'Copy would use stale data');
    fail = false;
    await refresh.click();
    await wait();
    check(calls.at(-1).get('risk_since') === anchor, 'An incomplete draft advanced the comparison time');
    await rows.first().getByRole('button').click();
    await page.locator('#drawer-title').getByText(/Задача #1$/).or(
      page.locator('#drawer-title').filter({hasText:/Задача #1$/})).first().waitFor({timeout:5000});
    await page.locator('#drawer-close').click();
    await page.locator('#team-brief').click();
    await wait();
    check(await refresh.isHidden() && !(await dialog.innerText()).includes('Риски проекта'), 'Summary modes mixed');
    return 'Risk draft OK: responsive, local timestamp, truncation, 503/retry, task link and ordinary summary';
  } finally {
    await page.unroute(filter, handler);
    if (original) await page.setViewportSize(original);
    await page.goto(start.href);
  }
}
