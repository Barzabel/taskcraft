// Playwright. Start python scripts/probe_coordination.py --board PORT, open
// /?project=coordination-probe&view=team and run this on the temporary board.
async (page) => {
  const project = 'coordination-probe';
  if (new URL(page.url()).hostname !== '127.0.0.1' || (await page.locator('#selector-name').textContent()) !== project)
    throw Error('Open the temporary coordination-probe board first');
  const team = page.locator('#team');
  const links = team.locator('#team-queue .team-link');
  const helper = team.locator('[data-team-focus="agent-qa"]');
  await helper.waitFor();
  if (!(await helper.innerText()).includes('Помочь dev') || (await links.count()) !== 2)
    throw Error('Missing independent helper or path warnings');
  if ((await team.locator('aside').count()) || !(await team.innerText()).includes('<aside>'))
    throw Error('Untrusted plan must render as text');
  for (const width of [1366, 820, 390, 320]) {
    await page.setViewportSize({ width, height: 740 });
    const overflow = await team.evaluate((el) =>
      [el, ...el.querySelectorAll('.find-entry, .team-link')].some((n) => n.scrollWidth > n.clientWidth + 1));
    if (overflow) throw Error('Team panel overflows at ' + width);
  }
  await page.setViewportSize({ width: 1366, height: 840 });
  const drawer = page.locator('#drawer-body');
  await links.first().focus();
  await page.keyboard.press('Enter');
  await drawer.locator('.team-history summary').click();
  await drawer.locator('.team-attempt').filter({ hasText: 'Проверяю округление <aside>' }).waitFor();
  if (await drawer.locator('.team-attempt aside').count()) throw Error('Unsafe plan in history');
  await page.keyboard.press('Escape');
  await drawer.waitFor({ state: 'hidden' });
  if (!(await links.first().evaluate((el) => document.activeElement === el)))
    throw Error('Focus did not return to the overlapping task link');
  await helper.click();
  await drawer.locator('.team-history summary').click();
  await drawer.locator('.team-attempt').filter({ hasText: 'Сверяю формулу' }).waitFor();
  await page.keyboard.press('Escape');
  await drawer.waitFor({ state: 'hidden' });
  await page.locator('#team-stats').click();
  await page.locator('#stats-content').getByText(/Между попытками/).waitFor();
  const timeline = page.locator('.metric-timeline');
  await timeline.locator('summary').click();
  const entries = timeline.locator('li');
  await entries.first().waitFor();
  if (/\b(null|undefined|NaN)\b|\[object /.test(await page.locator('#stats-content').innerText()))
    throw Error('Leaked an empty value into the statistics panel');
  if ((await entries.count()) !== 4 || !(await timeline.innerText()).includes('полная стоимость неизвестна'))
    throw Error('Incomplete attempts or price coverage');
  if (!(await timeline.locator('.timeline-track span').evaluateAll((bars) =>
    bars.length === 4 && bars.every((bar) => {
      const rect = bar.getBoundingClientRect(), track = bar.parentElement.getBoundingClientRect();
      return rect.width >= 1 && rect.left >= track.left - 1 && rect.right <= track.right + 1;
    })))) throw Error('Invisible or out-of-bounds intervals');
  await timeline.locator('select').selectOption('3');
  await timeline.getByText(/полная стоимость 0,0007/).waitFor();
  if ((await entries.count()) !== 2 || !(await entries.last().innerText()).includes('qa'))
    throw Error('Wrong task timeline or actual usage sum');
  await page.locator('#stats-reload').click();
  await page.waitForFunction(() => !document.querySelector('#stats-reload').disabled);
  await timeline.getByText(/полная стоимость 0,0007/).waitFor();
  if ((await timeline.locator('select').inputValue()) !== '3') throw Error('Lost filter on refresh');
  for (const width of [820, 390, 320]) {
    await page.setViewportSize({ width, height: 740 });
    if (await page.locator('#stats-content').evaluate((el) => el.scrollWidth > el.clientWidth + 1))
      throw Error('Timeline overflows at ' + width);
  }
  await page.keyboard.press('Escape');
  return 'COORDINATION BOARD OK: responsive layout, safe plans, both links, focus, intervals, filtering, costs, refresh';
}
