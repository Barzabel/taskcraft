// Playwright. Start a disposable server with python scripts/probe_team.py --recovery-board PORT.
async (page) => {
  const project = 'recovery-probe';
  const { origin, hostname } = new URL(page.url());
  if (hostname !== '127.0.0.1' || (await page.locator('#selector-name').textContent()) !== project)
    throw Error('Select the isolated recovery-probe project');
  const api = (path) => origin + '/api/' + path + '?project=' + project;
  const get = async (path) => (await page.request.get(api(path))).json();
  const before = await get('team');
  if (before.queue.map((t) => t.reason).join(',') !== 'expired,expired,disconnected')
    throw Error('Start with a fresh recovery fixture');
  const notice = page.locator('#attention-items [data-key^="recover:"]');
  const drawer = page.locator('#drawer-body');
  const form = drawer.locator('.team-recovery');
  const owner = form.locator('select:enabled');
  const submit = form.getByRole('button', { name: 'Подтвердить возврат' });
  const open = async (id) => {
    await page.locator('[data-key="recover:' + id + '"]').click();
    await owner.waitFor();
    const options = await owner.locator('option').allTextContents();
    if (options.join(',') !== 'Без назначения,next') throw Error('Incompatible candidate');
  };
  await notice.nth(1).waitFor();
  if ((await notice.count()) !== 2) throw Error('Disconnected work offered for return too early');
  await page.locator('#team-nav').click();
  await page.locator('#team-brief').click();
  await page.locator('#brief-copy:enabled').waitFor();
  const summary = page.locator('#brief-text');
  if (!(await summary.innerText()).includes('Сверены договоры <aside>') || (await summary.locator('aside').count()))
    throw Error('Missing or unsafe progress note in team summary');
  await page.keyboard.press('Escape');
  await page.locator('#board-nav').click();
  await open(1);
  await drawer.locator('.team-history summary').click();
  await drawer.locator('.team-attempt').filter({ hasText: 'Сверены договоры <aside>' }).waitFor();
  if (await drawer.locator('.team-attempt aside').count()) throw Error('Unsafe note');
  for (const width of [1366, 780, 390, 320]) {
    await page.setViewportSize({ width, height: 680 });
    if (await drawer.evaluate((el) => el.scrollWidth > el.clientWidth + 1))
      throw Error('Recovery form overflow at ' + width);
  }
  await owner.selectOption('next');
  await submit.click();
  await drawer.locator('.team-headline').filter({ hasText: 'Возвращено в очередь' }).waitFor();
  await drawer.locator('.team-attempt').filter({ hasText: 'Сверены договоры' }).waitFor();
  const returned = (await get('team')).queue.find((t) => t.id === 1);
  if (returned.status !== 'pending' || returned.owner !== 'next' || returned.claimed_by || returned.recovery)
    throw Error('Incorrect routing after return');
  const context = (await (await page.request.get(api('context') + '&id=1')).json()).text;
  if (!['Прервана попытка №1', 'Сверены договоры', 'трёх гостей'].every((t) => context.includes(t)))
    throw Error('Incomplete recovery context');
  await page.keyboard.press('Escape');
  await open(2);
  // Another client returns this attempt first. The original form must not change its routing.
  await owner.selectOption('next');
  const url = api('tasks/2/queue');
  await page.route(
    url,
    async (route) => {
      const changed = await page.request.post(url, {
        data: { ...route.request().postDataJSON(), owner: null },
      });
      if (!changed.ok()) throw Error(await changed.text());
      await route.continue();
    },
    { times: 1 },
  );
  const response = page.waitForResponse((r) => r.url() === url && r.request().method() === 'POST');
  await submit.click();
  if ((await response).status() !== 409) throw Error('Stale request accepted');
  await form.waitFor({ state: 'detached' });
  await notice.waitFor({ state: 'detached' });
  const after = await get('team');
  if (
    after.queue.find((t) => t.id === 2).owner !== null ||
    after.queue.find((t) => t.id === 3).reason !== 'disconnected'
  )
    throw Error('A different assignment was overwritten');
  await page.keyboard.press('Escape');
  await page.setViewportSize({ width: 1366, height: 840 });
  return 'Recovery OK: disconnected, expired, owner, context, history, stale client, mobile';
}
