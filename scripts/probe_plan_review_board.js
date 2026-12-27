// Run on a fresh "probe_plan_review.py --board" with either binary.
// Count task-to-task transitions, excluding reading, scrolling and decisions.
async page => {
  const { origin, hostname, searchParams } = new URL(page.url());
  if (hostname !== '127.0.0.1' || searchParams.get('probe') !== 'plan-review')
    throw Error('Open the disposable URL from probe_plan_review.py --board');
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const errors = [], counts = [];
  const fail = err => errors.push(err.message);
  page.on('pageerror', fail);
  page.setDefaultTimeout(20000);
  const drawer = page.locator('#drawer-body');
  const family = drawer.locator('.task-family');
  const links = family.locator('.family-link');
  const opened = title => drawer.locator('.drawer-subject').filter({ hasText:title }).waitFor();
  const labels = [
    ['Проверка не задана','Принято человеком'], ['Проверено через CLI','Ждёт приёмки'],
    ['Старый отчёт','нужна новая проверка'], ['Ждёт #4'], ['Ждёт проверки'],
    ['На доработке'], ['Проверка не задана'], ['Ещё не сдано'], ['Проверка не задана'],
    ['Проверено по внешнему отчёту','Принято человеком'], ['Старый отчёт'],
    ['Проверка не задана','Ждёт приёмки']
  ];
  const inspect = async (n) => {
    const project = encodeURIComponent('Витрина' + n);
    const { tasks } = await (await page.request.get(origin + '/api/tasks?project=' + project)).json();
    check(tasks.length === n + 1 && tasks[0].subject === 'Проверить расчёт корзины' &&
      tasks.slice(1).every(t => t.parent === 1), 'Unexpected sample data');
    await page.goto(origin + '/?project=' + project + '&task=1');
    await opened(tasks[0].subject);
    check(await links.count() === n, 'Missing children');
    const summary = family.locator('.family-summary');
    const candidate = await summary.count() === 1;
    let transitions = 0;
    for (const [i, child] of tasks.slice(1).entries()) {
      const link = links.nth(i);
      check((await link.innerText()).includes(child.subject), 'Missing title ' + child.id);
      if (candidate) {
        const detail = await link.locator('.family-detail').innerText();
        check(labels[i].every(label => detail.includes(label)), 'Incorrect result ' + child.id + ' ' + detail);
        check(detail.includes('Принято человеком') === child.human_accepted, 'Acceptance ' + child.id);
        if (child.id === 5) check(!detail.includes('#2') && !detail.includes('#3'), 'Resolved blockers');
      } else {
        await link.click();
        transitions++;
        await opened(child.subject);
        const accepted = drawer.locator('.accept-flag');
        check((await accepted.count() ? await accepted.isChecked() : false) === child.human_accepted,
          'Missing acceptance ' + child.id);
        if (child.workflow) check((await drawer.innerText()).includes('Проверка результата'), 'Missing history');
        await page.keyboard.press('Escape');
        transitions++;
        await opened(tasks[0].subject);
      }
    }
    counts.push({ n, transitions, candidate });
    return { candidate, project, tasks };
  };
  try {
    await page.setViewportSize({ width:1280, height:920 });
    for (const size of [1, 12]) await inspect(size);
    const { candidate, project, tasks } = await inspect(4);
    check(counts.every(c => c.candidate === candidate), 'Inconsistent summary');
    if (!candidate) return { counts, errors };
    const summary = family.locator('.family-summary');
    check((await summary.innerText()).includes('Проверено 1 · Принято 1'), 'Totals');
    const widths = [];
    for (const width of [1280, 768, 375, 320]) {
      await page.setViewportSize({ width, height:812 });
      await family.scrollIntoViewIfNeeded();
      const overflow = await drawer.evaluate(d => [d, ...d.querySelectorAll('.task-family, .family-link, .family-copy')]
        .some(node => node.scrollWidth > node.clientWidth + 1));
      check(!overflow, 'Horizontal overflow on ' + width);
      widths.push(width);
    }
    const filter = family.locator('.family-filter');
    await filter.focus();
    await page.keyboard.press('Enter');
    check(await family.locator('.family-link:visible').count() === 3 && !await links.first().isVisible(),
      'Incorrect attention filter');
    await page.keyboard.press('Space');
    check(await family.locator('.family-link:visible').count() === 4, 'Filter did not reset');

    // Only the child changes. The parent stays open with a draft and keyboard focus.
    const comment = drawer.locator('#comment-input-1');
    await comment.fill('Оставить в черновике');
    const checked = family.locator('[data-family-id="3"]');
    await checked.focus();
    const t = tasks[2];
    check(t.id === 3 && t.subject === 'Сохранить скидку при обновлении' && !t.human_accepted, 'Use fresh data');
    const response = await page.request.post(origin + '/api/tasks/3/accept?project=' + project, {
      data:{ accepted:true, expected:{ updated_at:t.updated_at, result:t.result, revision:t.workflow.candidate.revision } }
    });
    check(response.ok(), 'Could not accept disposable task ' + response.status());
    await checked.filter({ hasText:'Принято человеком' }).waitFor();
    check((await summary.innerText()).includes('Проверено 1 · Принято 2'), 'Stale counters');
    check(await checked.evaluate(node => document.activeElement === node), 'Lost focus');
    check(await comment.inputValue() === 'Оставить в черновике', 'Lost draft');
    await page.keyboard.press('Enter');
    await opened(t.subject);
    await page.keyboard.press('Escape');
    await opened(tasks[0].subject);
    return { counts, widths, focus:true, draft:true, errors };
  } finally {
    page.off('pageerror', fail);
    check(!errors.length, JSON.stringify(errors));
  }
}
