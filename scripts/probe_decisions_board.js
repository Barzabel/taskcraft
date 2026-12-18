// Playwright MCP on scripts/probe_decisions.py --board PORT at /?project=lab1.
async (page) => {
  const start = new URL(page.url()), viewport = page.viewportSize();
  if (start.hostname !== '127.0.0.1' || start.searchParams.get('project') !== 'lab1' ||
      await page.locator('#selector-name').textContent() !== 'lab1')
    throw Error('Select lab1 on the isolated decisions fixture');
  const dialog = page.locator('#process-dialog');
  const button = name => dialog.getByRole('button', { name, exact: true });
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const visible = text => dialog.getByText(text, { exact: true }).waitFor({ timeout: 5000 });
  const groups = dialog.locator('section.process-item').filter({
    has: page.locator('h3').filter({ hasText: /^lab\d+ · #/ }),
  });
  const answers = area => area.getByRole('button', { name: 'Ответить', exact: true });
  const links = area => area.getByRole('link', { name: 'Открыть карточку', exact: true });
  const filter = dialog.getByLabel('Адресат', { exact: true });
  const blocked = [];
  let localReads = 0, hiddenTask = null;
  let failNext = null;
  const guard = route => {
    const request = route.request(), url = new URL(request.url());
    if (url.origin !== start.origin || request.method() !== 'GET') {
      blocked.push(request.method() + ' ' + url.pathname);
      return route.abort();
    }
    if (url.pathname + url.search === failNext) {
      failNext = null;
      return route.fulfill({ status: 503, json: { error: 'Offline fixture' } });
    }
    if (url.pathname === '/api/processes') {
      localReads++;
      if (hiddenTask) return route.fulfill({ json:hiddenTask });
    }
    return route.continue();
  };
  async function fullQueue() {
    await visible('Карточек 3 · действий 4');
    check(await groups.count() === 3, 'Expected one group per project and task');
    for (const project of ['lab2', 'lab4', 'lab7']) {
      const group = groups.filter({ hasText: project + ' · #7 ' + project + ' task 7' });
      check(await group.count() === 1, 'Missing or duplicate group: ' + project);
      const text = await group.innerText();
      const question = project !== 'lab7', material = project !== 'lab2';
      check(await answers(group).count() === Number(question), 'Wrong answer count: ' + project);
      if (question) check(text.includes('Decision ' + project + '?') && text.includes('для pm'),
        'Question routed incorrectly: ' + project);
      check(await links(group).count() === Number(material), 'Wrong material count: ' + project);
      if (!material) continue;
      check(text.includes('На приёмку · версия 2 · автор dev') && !text.includes('версия 1'),
        'Expected only the latest material: ' + project);
      const link = links(group), url = new URL(await link.getAttribute('href'), start);
      check(url.origin === start.origin && url.pathname === '/' && url.searchParams.get('project') === project &&
        url.searchParams.get('task') === '7' && await link.getAttribute('target') === '_blank',
        'Incorrect cross-project link: ' + project);
    }
  }
  await page.route('**/*', guard);
  try {
    await page.setViewportSize({ width: 1366, height: 800 });
    check(await page.locator('#inbox-count').textContent() === '4', 'Incorrect workspace count');
    await page.locator('#inbox-nav').click();
    await fullQueue();
    check(localReads === 0 && !await dialog.locator('nav').count(), 'Global inbox loaded project forms');
    await filter.fill('absent');
    await button('Закрыть').click();
    await page.locator('#inbox-nav').click();
    await fullQueue();
    check(await filter.inputValue() === '', 'An old recipient silently hid the queue');
    await button('Закрыть').click();
    await page.locator('#process-btn').click();
    await visible('Решения по всем проектам');
    await fullQueue();
    for (const width of [1366, 375, 320]) {
      await page.setViewportSize({ width, height: 800 });
      for (const area of [page.locator('html'), dialog, dialog.locator('main'), groups]) {
        const fits = await area.evaluateAll(nodes => nodes.length && nodes.every(el =>
          el.clientWidth > 0 && el.scrollWidth <= el.clientWidth + 1 &&
          el.getBoundingClientRect().left >= -1 && el.getBoundingClientRect().right <= innerWidth + 1));
        check(fits, 'Decisions overflow at ' + width + ' px: ' + area);
      }
    }
    await filter.fill('pm');
    check(await groups.count() === 2 && await answers(groups).count() === 2 &&
      await links(groups).count() === 0 && !/На приёмку|lab7/.test((await groups.allTextContents()).join(' ')),
      'Recipient filter retained material or lost a question');
    await filter.fill('absent');
    check(await groups.count() === 0, 'Unknown recipient still has decisions');
    await filter.fill('');
    await fullQueue();

    // Each read can fail independently. Neither recovery submits a decision.
    failNext = '/api/decisions?materials=1';
    await button('Обновить').click();
    const failed = 'Очередь решений временно недоступна.';
    await visible(failed);
    check(!failNext && await groups.count() === 0, 'Failed refresh left stale actions');
    await visible('Запросить решение');
    await button('Обновить').click();
    await fullQueue();
    check(await dialog.getByText(failed).isHidden(), 'Stale failure on recovery');

    failNext = '/api/processes?project=lab1';
    await button('Обновить').click();
    const unavailable = 'Процессы текущего проекта недоступны. Запросить решение пока нельзя.';
    await visible(unavailable);
    await fullQueue();
    check(!failNext && await dialog.getByText('Запросить решение', { exact: true }).isHidden() &&
      await button('Отправить вопрос').isHidden(), 'Unavailable project left a stale local form');
    await button('Обновить').click();
    await visible('Запросить решение');
    check(await button('Отправить вопрос').isVisible() && await dialog.getByText(unavailable).isHidden(),
      'Local form was not restored');
    await fullQueue();
    await button('Закрыть').click();
    await page.setViewportSize({width:1366, height:800});
    await page.locator('.card[data-id="2"] .card-subject').click();
    hiddenTask = await (await page.request.get(start.origin + '/api/processes?project=lab1')).json();
    hiddenTask.tasks = hiddenTask.tasks.filter(t => t.id !== 2);
    await page.locator('[data-process-task="2"]').click();
    await visible('Задача больше недоступна.');
    check(!await dialog.locator('form').count(), 'A different task was selected silently');
    await button('Закрыть').click();
    await page.locator('#drawer-close').click();
    check(!blocked.length, 'Unexpected requests: ' + blocked.join(', '));
    return 'Decisions OK: 3 cards, 4 actions, links, v2, filter, inbox and project recovery, 320/375/1366';
  } finally {
    if (await dialog.isVisible()) await button('Закрыть').click();
    await page.unroute('**/*', guard);
    if (viewport) await page.setViewportSize(viewport);
  }
}
