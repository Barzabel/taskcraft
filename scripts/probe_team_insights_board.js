// Open /?project=coordination-probe&view=team on the disposable probe_team_insights.py --board PORT server.
async (page) => {
  if (new URL(page.url()).hostname !== '127.0.0.1' ||
      (await page.locator('#selector-name').textContent()) !== 'coordination-probe')
    throw Error('Open the disposable insights board first');
  await page.locator('#team-queue').getByText(/Ожидание внешнего сервиса/).waitFor({ timeout: 5000 });
  await page.locator('#team-stats').click();
  const stats = page.locator('#stats-content');
  await stats.getByText('Бюджет проекта').waitFor({ timeout: 5000 });
  if ((await stats.locator('.model-usage').count()) !== 2 || !(await stats.innerText()).includes('0,005'))
    throw Error('Budget or model attribution missing');
  const critical = stats.locator('.metric-critical');
  await critical.locator('summary').click();
  await critical.locator('select').selectOption('3');
  const reported = critical.locator('li[data-source=reported]').filter({ hasText: '#3 → #1' });
  await reported.first().waitFor({ timeout: 5000 });
  await page.locator('#stats-reload').click();
  await reported.first().waitFor({ timeout: 5000 });
  if ((await critical.locator('select').inputValue()) !== '3') throw Error('Lost filter on reload');
  async function checkWidth(area) {
    for (const width of [1366, 820, 390, 320]) {
      await page.setViewportSize({ width, height: 780 });
      const overflow = await area.evaluate((el) =>
        [el, ...el.querySelectorAll('li, .team-attempt, .model-usage')].some((n) => n.scrollWidth > n.clientWidth + 1));
      if (overflow || /\b(null|undefined|NaN)\b/.test(await area.innerText())) throw Error('Invalid layout at ' + width);
    }
  }
  await checkWidth(stats);
  await page.locator('#stats-close').click();
  await page.locator('#team-queue [data-team-id="1"]').click();
  const evidence = page.locator('#drawer-body .team-conflicts');
  await evidence.locator('summary').click();
  await evidence.locator('article').first().waitFor({ timeout: 5000 });
  if ((await evidence.locator('article').count()) !== 2 || (await evidence.locator('img, script').count()))
    throw Error('Wrong number of conflicts or unsafe HTML');
  await checkWidth(evidence);
  await evidence.locator('button').filter({ hasText: '№2' }).first().click();
  await page.waitForFunction(() => new URL(location.href).searchParams.get('comment') === '2', null, { timeout: 5000 });
  await page.setViewportSize({ width: 1366, height: 840 });
  return 'OK: declared wait, shared limit, two models, dependency path, evidence, source link, four widths';
}
