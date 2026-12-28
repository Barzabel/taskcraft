// Run via playwright-cli run-code on a fresh probe_board_manager.py --board.
async page => {
  const { origin, hostname, searchParams } = new URL(page.url());
  if (hostname !== '127.0.0.1' || searchParams.get('probe') !== 'board-manager')
    throw Error('This probe requires the disposable board manager fixture');
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const errors = [], actions = [], widths = [];
  const fail = err => errors.push(err.message);
  const observe = r => {
    if (r.method() === 'POST' && r.url().includes('/manager?')) actions.push(r.postDataJSON().action);
  };
  page.setDefaultTimeout(25000);
  page.on('pageerror', fail);
  page.on('request', observe);
  try {
    const project = 'coordination-probe';
    const snapshot = async () => (await page.request.get(origin + '/api/tasks?project=' + project + '&attention=1')).json();
    const before = await snapshot();
    check(before.tasks.length === 10 && before.tasks[0].subject === 'Проверить расчёт корзины' &&
      before.manager?.agent_id === 'boss' && !before.manager.run, 'Unexpected fixture');
    const go = id => page.goto(origin + '/?project=' + project + '&task=' + id);
    const action = page.locator('#manager-action');
    const dialog = page.getByRole('dialog', { name:'Проверьте назначения' });
    const confirm = dialog.locator('#manager-confirm');
    const panel = page.locator('.manager-panel');
    const family = page.locator('.task-family');
    const draft = page.locator('#comment-input-1');
    const fits = async node => node.evaluate(n => n.scrollWidth <= n.clientWidth + 1);
    const start = () => action.click();
    await go(2);
    await family.waitFor();
    check(!await action.count(), 'Action leaked to child');
    await go(1);
    await action.waitFor();
    const writing = await draft.count();
    if (writing) await draft.fill('Черновик остаётся в карточке');
    for (const width of [1280, 375, 320]) {
      await page.setViewportSize({width, height:width > 800 ? 920 : 740});
      await action.focus();
      await page.keyboard.press('Enter');
      await confirm.waitFor();
      check(await dialog.locator('li').count() === 8 && await dialog.locator('li:not([data-skip])').count() === 2,
        'Expected exactly two assignments');
      const text = await dialog.innerText();
      for (const part of ['Аналитик', 'Разработчик', 'Проверить тег <img> в письме', 'Только чтение',
          'зависимости', 'процесс проверки', 'профиля', 'Приёмка']) check(text.includes(part), part);
      check(!await dialog.locator('img').count(), 'Unsafe HTML from task');
      check(await fits(dialog) && await fits(dialog.locator('#manager-rows')) && await fits(family), 'Overflow ' + width);
      widths.push(width);
      await page.keyboard.press('Escape');
      await dialog.waitFor({state:'hidden'});
      check(await action.evaluate(n => n === document.activeElement), 'Lost focus');
    }
    check(!actions.includes('start') && !(await snapshot()).manager.run, 'Preview started work');
    await page.setViewportSize({width:1280, height:920});
    await start();
    await confirm.click();
    await panel.getByText('Два отчёта сохранены. Проверьте расчёт перед приёмкой.').waitFor();
    check((await panel.innerText()).includes('2 из 2'), 'Missing summary');
    if (writing) check(await draft.inputValue() === 'Черновик остаётся в карточке', 'Lost draft');
    const done = await snapshot();
    check(done.manager.run.phase === 'done' && done.tasks.filter(t => t.status === 'completed').length === 2,
      'Unexpected work');
    check(!done.tasks.some(t => t.human_accepted), 'Accepted on behalf of user');
    await start();
    await confirm.waitFor();
    check((await dialog.locator('li:not([data-skip])').innerText()).includes('Тестировщик'), 'QA became eligible');
    await confirm.click();
    await panel.getByText(/В работе/).waitFor();
    await panel.getByRole('button', {name:'Остановить'}).click();
    await panel.getByText(/Запуск остановлен/).waitFor();
    check(actions.filter(a => a === 'start').length === 2 && actions.filter(a => a === 'stop').length === 1,
      'Duplicate action');
    check(!errors.length, errors.join('\n'));
    return {widths, actions, writing:!!writing, stopped:true, errors};
  } finally {
    page.off('pageerror', fail);
    page.off('request', observe);
  }
}
