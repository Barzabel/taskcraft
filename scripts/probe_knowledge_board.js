// Playwright. Select an empty project named knowledge-probe on an isolated local server.
async (page) => {
  const name = 'knowledge-probe';
  const { origin, hostname } = new URL(page.url());
  const api = origin + '/api/';
  const tasks = await (await page.request.get(api + 'tasks?project=' + name)).json();
  if (
    hostname !== '127.0.0.1' ||
    tasks.project !== name ||
    tasks.tasks.length ||
    (await page.locator('#selector-name').textContent()) !== name
  )
    throw Error('Select an empty local knowledge-probe project');
  const errors = [];
  page.on('pageerror', (e) => errors.push(e.message));
  const post = async (path, data) => {
    const reply = await page.request.post(api + path, { data });
    if (!reply.ok()) throw Error(await reply.text());
    return reply.json();
  };
  const make = (subject) => post('tasks', { project: name, subject });
  const first = await make('Проверить расчёт по плану');
  const second = await make('Сравнить договоры');
  await post('tasks/' + first.id + '/comments?project=' + name, {
    author: 'Нина',
    role: 'analyst',
    text: 'Скидка 10% <img src=x> по договору',
  });
  await page.reload();
  await page.locator('#search-nav:enabled').waitFor();
  await page.keyboard.press('/');
  const search = async (text) => {
    await page.locator('#find-query').fill(text);
    await page.keyboard.press('Enter');
  };
  await search('РАСЧЕТ скидка');
  const rows = page.locator('.find-entry');
  await page.locator('.hit-quote').waitFor();
  if ((await rows.count()) !== 1 || (await rows.locator('img').count()))
    throw Error('Search result mismatch');
  await page.getByLabel('В подборку #' + first.id).check();
  await search('Сравнить');
  await page.getByLabel('В подборку #' + second.id).check();
  await page.getByText('Собрать контекст · 2/5').click();
  const brief = page.locator('#brief');
  await brief.getByText(/Скидка 10%/).waitFor();
  const body = await brief.locator('#brief-text').textContent();
  if (!body.includes('договоры') || !body.includes('расчёт')) throw Error('Incomplete collection');
  await page.keyboard.press('Escape');
  await page.locator('.hit-title').click();
  await page.getByText('В очередь команды', { exact: true }).click();
  await page.locator('.team-publish select').selectOption('analysis');
  await page.getByText('Поставить в очередь', { exact: true }).click();
  await page.getByText('Назначение в очереди', { exact: true }).waitFor();
  await page.getByText('Контекст для агента', { exact: true }).click();
  await brief.locator('#brief-copy:enabled').waitFor();
  await page.keyboard.press('Escape');
  await page.keyboard.press('Escape');
  if ((await page.locator('#find-query').inputValue()) !== 'Сравнить') throw Error('Lost search');
  await page.getByRole('button', { name: 'Исследования', exact: true }).click();
  await page
    .locator('.hit-reason')
    .getByText(/аналитика/)
    .or(page.locator('.hit-reason').filter({ hasText: 'аналитика' }))
    .first()
    .waitFor();
  await page.locator('#team-nav').click();
  await page
    .locator('#team-queue')
    .getByText('Нет подходящего исполнителя', { exact: true })
    .waitFor();
  for (const width of [320, 390, 840, 1366]) {
    await page.setViewportSize({ width, height: 800 });
    for (const id of ['team', 'search']) {
      await page.locator('#' + id + '-nav').click();
      if (await page.evaluate(() => document.documentElement.scrollWidth > innerWidth))
        throw Error('Overflow ' + id + width);
    }
  }
  // Start in the destination card. Pin evidence from a filtered result, not a copy
  // of the current comment. A second client may update it or change the list.
  await page.locator('#knowledge').getByRole('button', { name: 'Сбросить', exact: true }).click();
  await search('#' + second.id);
  const title = page.locator('#find-results .hit-title');
  await title.click();
  await page.getByText('Найти источники', { exact: true }).click();
  const target = page.getByLabel('В подборку #' + second.id);
  if (!(await target.isDisabled())) throw Error('A task can select itself');
  await page.setViewportSize({ width: 320, height: 640 });
  const toggle = page.getByRole('button', { name: /^Фильтры/ });
  await toggle.click();
  await page.getByLabel('Все источники').selectOption('comment');
  await toggle.click();
  if ((await toggle.innerText()) !== 'Фильтры · 1') throw Error('Missing filter count');
  await search('скидка');
  await page.getByLabel('В подборку #' + first.id).check();
  if (await page.locator('#knowledge').evaluate((el) => el.scrollWidth > el.clientWidth + 1))
    throw Error('Narrow search overflow');
  await page.getByText('Закрепить в задаче', { exact: true }).click();
  const dialog = page.locator('#source-dialog');
  const preview = dialog.locator('.source-preview');
  await preview.filter({ hasText: 'Скидка 10%' }).waitFor();
  if (
    (await preview.locator('img').count()) ||
    (await page.locator('#source-target').inputValue()) !== String(second.id)
  )
    throw Error('Incorrect destination or unsafe preview');
  const checkWidth = async (selector) => {
    if (await page.locator(selector).evaluate((el) => el.scrollWidth > el.clientWidth + 1))
      throw Error('Overflow ' + selector + ' at ' + page.viewportSize().width);
  };
  await page.setViewportSize({ width: 320, height: 580 });
  await checkWidth('#source-dialog');
  await checkWidth('.source-body');
  await dialog.locator('#source-note').fill('Сверить ставку');
  await dialog.locator('#source-submit').click();
  const row = page.locator('#drawer-body .source-row');
  await row.filter({ hasText: 'Сверить ставку' }).waitFor();
  await checkWidth('#drawer-body');
  await row.locator('.hit-title').click();
  await page.locator('#drawer-body .drawer-subject').filter({ hasText: first.subject }).waitFor();
  await page.keyboard.press('Escape');
  const edit = page.getByLabel('Изменить источник #' + first.id);
  await edit.click();
  const focus = dialog.getByLabel('Фраза для #' + first.id);
  if ((await dialog.getByLabel('Раздел задачи #' + first.id).inputValue()) !== 'comment')
    throw Error('Lost filter');
  await focus.fill('ошибочный запрос');
  await preview.locator('.source-warning').waitFor();
  await focus.fill('скидка');
  await preview.filter({ hasText: 'Скидка 10%' }).waitFor();
  await dialog.locator('#source-note').fill('Ставка для новых договоров');
  await dialog.locator('#source-submit').click();
  await row.filter({ hasText: 'Ставка для новых договоров' }).waitFor();
  // Reproduce a second client editing this source while the dialog is open.
  await edit.click();
  await dialog.locator('#source-note').fill('Мой черновик');
  const path = 'tasks/' + second.id + '/sources?project=' + name;
  await post(path, {
    revision: 2,
    remove: [first.id],
    add: [{ id: first.id, focus: 'скидка', source: 'comment', note: 'Правка коллеги' }],
  });
  await row.filter({ hasText: 'Правка коллеги' }).waitFor({ timeout: 10000 });
  const conflict = page.waitForResponse(
    (r) => r.url() === api + path && r.request().method() === 'POST',
  );
  await dialog.locator('#source-submit').click();
  await dialog.locator('#source-error').filter({ hasText: 'изменился' }).waitFor();
  if (
    (await conflict).status() !== 409 ||
    (await dialog.locator('#source-note').inputValue()) !== 'Мой черновик'
  )
    throw Error('Concurrent edit was not protected');
  await page.keyboard.press('Escape');
  await page.locator('#drawer-root :focus').waitFor();
  await post('tasks/' + first.id + '/comments?project=' + name, {
    author: 'Нина',
    role: 'analyst',
    text: 'Теперь скидка 12% для новых договоров',
  });
  await page.reload();
  await page.locator('#search-nav:enabled').click();
  await search('#' + second.id);
  await title.click();
  await page.getByText('Контекст для агента', { exact: true }).click();
  await brief.locator('#brief-copy:enabled').waitFor();
  const live = await brief.locator('#brief-text').textContent();
  if (
    !live.includes('Правка коллеги') ||
    live.includes('Мой черновик') ||
    !live.includes('скидка 12%') ||
    live.includes('Скидка 10%')
  )
    throw Error('Missing or stale source after reload');
  await page.keyboard.press('Escape');
  const detach = page.getByLabel('Открепить источник #' + first.id);
  await detach.click();
  await row.getByText('Отмена', { exact: true }).click();
  await detach.click();
  await row.getByText('Подтвердить', { exact: true }).click();
  await row.waitFor({ state: 'detached' });
  const saved = await (await page.request.get(api + 'sources?project=' + name + '&id=' + second.id)).json();
  if (saved.revision !== 4 || saved.items.length) throw Error('Detach failed');
  await page.locator('#drawer-close').click();
  await page.locator('#board-nav').click();
  await page.setViewportSize({ width: 1366, height: 800 });
  if (errors.length) throw Error(errors.join('\n'));
  return 'Knowledge OK: evidence, selection, queue, preview, attach, edit, conflict, focus, refresh, detach, mobile';
}
