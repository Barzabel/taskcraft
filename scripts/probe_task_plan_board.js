// Run once on a fresh "probe_workspace.py --board sample" with either binary.
// Count control actions, not time or keystrokes. End each trial on the parent.
async page => {
  const { origin, hostname, searchParams } = new URL(page.url());
  if (hostname !== '127.0.0.1' || searchParams.get('probe') !== 'workspace-sample')
    throw Error('Use the isolated sample board URL printed by probe_workspace.py');
  const project = 'Витрина', parent = 'Подготовить каталог';
  const base = origin + '/api/tasks?project=' + encodeURIComponent(project);
  const read = async () => (await (await page.request.get(base)).json()).tasks;
  const check = (ok, message) => { if (!ok) throw Error(message); };
  const initial = await read();
  check(initial.length === 2 && initial[0].subject === parent && initial[1].subject === 'Проверить наличие'
    && initial[1].parent === 1, 'Expected a fresh sample board, no changes made');
  const errors = [], counts = [];
  const fail = err => errors.push(err.message);
  page.on('pageerror', fail);
  page.setDefaultTimeout(20000);
  const task = name => page.locator('#drawer-root .drawer-subject').filter({ hasText:name }).waitFor();
  await page.goto(origin + '/?project=' + encodeURIComponent(project) + '&task=1');
  await task(parent);
  const hasPlan = !!await page.locator('#new-plan').count();
  let total = 2;
  for (const n of [1, 4, 12]) {
    const subjects = Array.from({ length:n }, (_, i) => 'Сверить раздел ' + n + '.' + (i + 1));
    let actions = 0;
    const click = async selector => { await page.locator(selector).click(); actions++; };
    const fill = async (selector, value) => { await page.locator(selector).fill(value); actions++; };
    if (hasPlan) {
      await click('#new-plan');
      await fill('#plan-text', subjects.map(t => '- [ ] ' + t).join('\n'));
      await click('#plan-submit');
      await page.locator('#plan-edit').waitFor();
      check((await read()).length === total, 'Preview wrote a card');
      check(await page.locator('#plan-rows li').count() === n, 'Wrong preview count');
      await click('#plan-submit');
      await page.locator('#plan-submit').filter({ hasText:'К задаче' }).waitFor();
      await click('#plan-submit');
    } else {
      for (const subject of subjects) {
        await click('#new-child');
        await fill('#form-subject', subject);
        await click('#form-submit');
        await task(subject);
        await page.keyboard.press('Escape');
        actions++;
        await task(parent);
      }
    }
    await task(parent);
    total += n;
    const saved = await read();
    check(saved.length === total && saved[0].subject === parent, 'Incomplete write');
    for (const name of subjects) {
      const t = saved.find(t => t.subject === name);
      check(t && t.parent === 1 && t.status === 'backlog' && t.priority === 'medium' &&
        !t.workflow && !t.owner && !t.blocked_by.length, 'Incorrect draft ' + name);
    }
    check(await page.locator('#drawer-root .family-link').count() === total - 1, 'Stale family list');
    counts.push({ n, actions });
  }
  if (hasPlan) {
    // At mobile width, test untrusted text, preview/edit and stale confirmation.
    await page.setViewportSize({ width:375, height:812 });
    const text = page.locator('#plan-text'), submit = page.locator('#plan-submit');
    const error = page.locator('#plan-error'), rows = page.locator('#plan-rows');
    await page.locator('#new-plan').click();
    await text.fill('- Проверить цену\n  Ожидается: 90\n- Исправить чек\n  После: 1');
    await page.locator('#plan-verify').check();
    await submit.click();
    await error.waitFor();
    check((await error.innerText()).includes('Строка 3'), 'Missing line number');
    check(await text.evaluate(t => t.value.slice(t.selectionStart, t.selectionEnd)) === '- Исправить чек',
      'Incorrect line selection');
    const plan = '- [x] Согласовать\n- Сохранить <img src=x>\n  Ожидается: 90\n- Сверить чек\n  После: 2\n  Ожидается: 95';
    await text.fill(plan);
    await submit.click();
    await rows.waitFor();
    check(await rows.locator('img').count() === 0 && (await rows.innerText()).includes('<img src=x>'), 'HTML injection');
    check((await page.locator('#plan-omitted').innerText()).endsWith('строках 1')
      && (await rows.innerText()).includes('После #'), 'Incorrect skip or missing relationship');
    check(await page.locator('#plan-dialog').evaluate(d => d.scrollWidth <= d.clientWidth + 1), 'Horizontal overflow');
    await page.locator('#plan-edit').click();
    check(await text.inputValue() === plan && await page.locator('#plan-verify').isChecked(), 'Draft lost');
    await submit.click();
    await rows.waitFor();
    const res = await page.request.post(origin + '/api/tasks', { data: { project, subject:'Параллельная карточка' } });
    check(res.ok(), 'Could not create concurrent card');
    await submit.click();
    await error.waitFor();
    check(await text.inputValue() === plan && (await read()).length === total + 1, 'Stale preview wrote cards');
    await submit.click();
    await rows.waitFor();
    await submit.click();
    await submit.filter({ hasText:'К задаче' }).waitFor();
    const saved = await read();
    check(saved.length === total + 3 && saved.at(-1).workflow.expected === '95'
      && saved.at(-1).blocked_by[0] === saved.at(-2).id, 'Wrong verification or dependencies');
    await rows.getByRole('button', { name:'Сверить чек' }).click();
    await task('Сверить чек');
    await page.keyboard.press('Escape');
    await task(parent);
    await page.locator('#new-plan').click();
    await page.keyboard.press('Escape');
    await page.locator('#plan-dialog').waitFor({ state:'hidden' });
    check(await page.locator('#new-plan').evaluate(b => b === document.activeElement), 'Lost focus');
    // Finish a real analysis and reuse its result. The copied source must stay editable.
    const source = '1. [x] Согласовано\n2) Проверить единицы\n3. [X] Готово\n4. Проверить формат\n  После: 2';
    const original = saved[0];
    const finish = await page.request.post(origin + '/api/tasks/1/personal?project=' + encodeURIComponent(project),
      { data:{action:'finish', result:source, expected_owner:original.owner, expected_status:original.status,
        expected_updated_at:original.updated_at, expected_result:original.result} });
    check(finish.ok(), 'Could not save result');
    await page.setViewportSize({ width:320, height:640 });
    await page.goto(origin + '/?project=' + encodeURIComponent(project) + '&task=1');
    await task(parent);
    await page.locator('#new-plan').click();
    check(await text.inputValue() === '', 'Unexpected automatic copy');
    await page.locator('#plan-source').click();
    check(await text.inputValue() === source, 'Wrong result copied');
    await text.fill(source + '\n  ' + 'X'.repeat(160));
    check(await page.locator('#plan-source').isHidden(), 'Source could replace current text');
    await submit.click();
    await rows.waitFor();
    check(await rows.locator('li').count() === 2 && (await page.locator('#plan-omitted').innerText()).endsWith('1, 3'),
      'Incorrect numbered preview');
    check(await rows.evaluate(r => r.scrollWidth <= r.clientWidth + 1), 'Long words overflow the preview');
    // Let the server save once, then lose the response on the way back.
    let writes = 0;
    const endpoint = '**/api/tasks/1/plan?*';
    const loseResponse = async route => {
      writes++;
      const applied = await route.fetch();
      check(applied.ok() && (await applied.json()).applied, 'Request failed before disconnect');
      await route.abort('failed');
    };
    await page.route(endpoint, loseResponse);
    try {
      await submit.click();
      await error.waitFor();
      check((await error.innerText()).includes('проверьте подзадачи'), 'Missing lost-response warning');
      check((await text.inputValue()).startsWith(source) && writes === 1, 'Lost text or retried automatically');
    } finally {
      await page.unroute(endpoint, loseResponse);
    }
    await submit.click();
    await error.filter({ hasText:'уже есть подзадача' }).waitFor();
    const after = await read();
    check(after[0].result === source && after.length === saved.length + 2
      && after.at(-1).blocked_by[0] === after.at(-2).id, 'Wrong state after lost response');
    await page.keyboard.press('Escape');
    await page.setViewportSize({ width:1280, height:720 });
  }
  page.off('pageerror', fail);
  check(!errors.length, errors.join('\n'));
  return { hasPlan, counts, mobile:hasPlan ? 'ok' : 'not applicable' };
}
