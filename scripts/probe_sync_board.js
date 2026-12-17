// Open the disposable sync fixture at /?project=coordination-probe&view=team.
async (page) => {
  if (new URL(page.url()).hostname !== '127.0.0.1' ||
      (await page.locator('#selector-name').textContent()) !== 'coordination-probe')
    throw Error('Open the temporary sync board first');
  const team = page.locator('#team');
  const person = (name) => team.locator('#team-agents .find-entry').filter({
    has: page.locator('.team-person').getByText(name, { exact: true }),
  });
  const claim = team.locator('[data-team-focus="claim-1"]');
  await claim.waitFor({ timeout: 5000 });
  const a = await person('a').innerText();
  const b = await person('b').innerText();
  if (!['Регистрация действует', 'Последний контакт', '#1 · Сверяю округление', 'Ожидание внешнего сервиса']
      .every((label) => a.includes(label))) throw Error('Missing registration, plan or wait');
  if (!b.includes('Прежняя сессия') || b.includes('Предыдущий план') || !b.includes('Регистрация действует'))
    throw Error('Replaced session misattributed');
  const old = await team.locator('#team-queue article').filter({ has: page.locator('[data-team-id="2"]') }).innerText();
  if (!old.includes('Прежняя сессия') || !old.includes('Предыдущий план') || !old.includes('Захват до'))
    throw Error('Lost previous attempt');
  const ready = team.locator('#team-queue article').filter({ has: page.locator('[data-team-id="3"]') });
  if (!(await ready.getByText('Рекомендуем c', { exact: true }).count()) ||
      !(await ready.getByText('Другие кандидаты · a, b', { exact: true }).count()))
    throw Error('Recommendation missing or repeated among other candidates');
  if (!(await person('c').innerText()).includes('Можно взять #3') ||
      !(await person('d').innerText()).includes('Регистрация истекла'))
    throw Error('Incorrect recommendation or expired registration');
  const original = page.viewportSize();
  try {
    for (const width of [1366, 820, 390, 320]) {
      await page.setViewportSize({ width, height: 780 });
      if (await team.evaluate((el) => [el, ...el.querySelectorAll('.find-entry, .team-link')]
        .some((n) => n.scrollWidth > n.clientWidth + 1))) throw Error('Overflow at ' + width);
    }
  } finally {
    if (original) await page.setViewportSize(original);
  }
  await claim.press('Enter');
  await page.locator('#drawer-body').waitFor({ timeout: 5000 });
  await page.keyboard.press('Escape');
  await team.locator('[data-team-focus="claim-1"]:focus').waitFor({ timeout: 5000 });
  return 'OK: current, replaced, available, expired, wait, plan, four widths, keyboard focus';
}
