// Run on a fresh fixture from probe_focus.py --board. Clipboard stays in the test context.
async page=>{
  const address = new URL(page.url());
  if(address.protocol!=='http:' || address.hostname!=='127.0.0.1' || address.searchParams.get('probe')!=='focus-6'){
    throw Error('Open the disposable probe_focus.py --board URL');
  }
  const catalog=await (await page.request.get(address.origin+'/api/workspace')).json();
  if (catalog.primary!=='Ledger' || catalog.projects.map(p=>p.name).sort().join(',')!=='Catalog,Dashboard,Ledger,Mail,Parser,Reports') throw Error('Unexpected projects');
  const ctx=await page.context().browser().newContext({viewport:{width:1350,height:910}});
  const p=await ctx.newPage(),errors=[],widths=[];
  p.setDefaultTimeout(16500);
  p.on('pageerror',e=>errors.push(e.message));
  const assert=(cond,message)=>{if(!cond) throw new Error(message)};
  try{
    await p.addInitScript(()=>{let value='';Object.defineProperty(navigator,'clipboard',{value:{writeText:async t=>{value=t},readText:async()=>value}})});
    await p.goto(address.href);
    await p.locator('.continue-task').first().waitFor();
    assert(await p.locator('.continue-task').count()===6,'projects');
    assert(await p.locator('.project-line').first().innerText().then(s=>s.includes('Parser')),'blocked first');
    await p.getByRole('button',{name:'Приостановить запуски'}).click();
    await p.getByRole('button',{name:'Возобновить запуски'}).click();
    await p.getByRole('button',{name:'Приостановить запуски'}).waitFor();

    const line=p.locator('.project-line').filter({hasText:'Dashboard'});
    await line.locator('.continue-task').click();
    await p.locator('#continue-body').filter({hasText:'Review proposal'}).waitFor();
    await p.locator('#continue-copy').click();
    await p.locator('#continue-note').filter({hasText:'Скопировано'}).waitFor();
    const copied=await p.evaluate(()=>navigator.clipboard.readText());
    assert(copied.includes('Dashboard')&&copied.includes('#2')&&copied.includes('--expect')&&!copied.includes('EXCLUDE'),'continuation');
    await p.locator('#continue-close').click();
    for(const width of [930,740,390,320]){
      await p.setViewportSize({width,height:840});
      const w=await p.evaluate(()=>({w:document.documentElement.scrollWidth,x:innerWidth,buttons:[...document.querySelectorAll('.continue-task')].every(b=>b.getBoundingClientRect().right<=innerWidth+1)}));
      widths.push(w);
      assert(w.w<=width+2&&w.buttons,JSON.stringify(w));

    }
    await line.locator('.project-next').click();
    await p.waitForFunction(()=>new URL(location.href).searchParams.get('task')==='2');
    assert(new URL(p.url()).searchParams.get('project')==='Dashboard','opened correct project');
    const button=p.locator('#open-advice');
    await button.click();
    await p.locator('#advice-question').fill('Is the boundary included?');
    await p.locator('#advice-excerpt').fill('n > 0 should be n >= 0');
    await p.locator('#advice-go').click();
    await p.locator('.advice-preview').filter({hasText:'Review proposal'}).waitFor();
    assert(await p.locator('#advice-dialog').evaluate(e=>e.scrollWidth<=e.clientWidth+1),'dialog overflow');
    await p.locator('#advice-reply').fill(JSON.stringify({verdict:'counterexample',evidence:'n=0',check:'test(0)'}));
    await p.locator('#advice-go').click();
    await p.locator('.advice-list').filter({hasText:'n=0'}).waitFor();
    // Real paid preview, no model or browser-side dispatch.
    await p.locator('#advice-route').selectOption('paid');
    const paid=p.locator('#advice-paid');
    assert(await paid.inputValue()==='default','legacy paid default');
    await paid.selectOption('balanced');
    await p.locator('#advice-go').click();
    const auto=p.locator('#advice-selection');
    await auto.waitFor({timeout:4500});
    assert((await auto.innerText()).includes('Mistral'),'review default');
    assert(!await p.locator('#advice-reply').count(),'copied answers must not train routing');
    assert(await p.locator('#advice-dialog').evaluate(e=>e.scrollWidth<=e.clientWidth+1),'preview overflow');
    await p.getByRole('button',{name:'Скопировать JSON'}).click();
    await p.locator('#advice-note').filter({hasText:'JSON скопирован'}).waitFor();
    const request=JSON.parse(await p.evaluate(()=>navigator.clipboard.readText()));
    assert(request.route==='paid'&&request.model==='auto'&&request.priority==='balanced'&&!request.public,'CLI request');
    await p.getByRole('button',{name:'Изменить вопрос'}).click();
    await p.locator('#advice-purpose').selectOption('proposal');
    await p.locator('#advice-go').click();
    await auto.filter({hasText:'DeepSeek'}).waitFor();
    assert((await auto.locator('strong').first().innerText()).includes('DeepSeek'),'proposal default');
    await p.getByRole('button',{name:'Изменить вопрос'}).click();
    await p.locator('#advice-purpose').selectOption('review');
    await paid.selectOption('cost');
    await p.locator('#advice-go').click();
    await auto.waitFor();
    assert((await auto.locator('strong').first().innerText()).includes('DeepSeek'),'cost choice');
    await p.getByRole('button',{name:'Изменить вопрос'}).click();
    // Only the history fixture is simulated so the test cannot spend money.
    const demo={current:true,packet:'a'.repeat(64),at:new Date().toISOString(),purpose:'review',
      route:'paid',model:'mistralai/mistral-5-nano',actual:'mistralai/mistral-5-nano',
      measurement:{priority:'balanced',cost_microusd:84,elapsed_ms:1000},
      reply:{verdict:'counterexample',evidence:'Boundary case',check:'Run example'}};
    let grades=0;
    await p.route('**/api/assist',async route=>{
      const q=route.request().postDataJSON();
      if(q.action==='history')return route.fulfill({json:{items:[demo]}});
      if(q.action==='verify'){
        assert(q.packet===demo.packet&&q.verification.method==='test'&&q.verification.passed===true
          &&q.verification.evidence==='Checked boundary using fixture','feedback body');
        demo.verification=q.verification;
        demo.usable=true;
        grades++;
        return route.fulfill({json:{usable:true,replay:false,status:'passed'}});
      }
      return route.continue();
    });
    const details=p.locator('#advice-body details').first();
    if(await details.evaluate(e=>e.open))await details.locator('summary').click();
    await details.locator('summary').click();
    const evidence=p.locator('.advice-list textarea');
    await evidence.waitFor();
    await p.getByRole('button',{name:'Подтвердить ответ'}).click();
    assert(grades===0,'empty input graded');
    await evidence.fill('Checked boundary using fixture');
    await p.getByRole('button',{name:'Подтвердить ответ'}).click();
    await p.locator('.advice-list').filter({hasText:'Ответ подтверждён'}).waitFor();
    assert(grades===1&&!await evidence.count(),'non-idempotent verification');
    await p.unroute('**/api/assist');
    await details.locator('summary').click();
    await p.locator('#advice-route').selectOption('free');
    const routeLabel=await p.locator('#advice-route').evaluate(e=>{
      const s=getComputedStyle(e), canvas=document.createElement('canvas'), ctx=canvas.getContext('2d');
      ctx.font=s.fontSize+' '+s.fontFamily;
      return {text:Math.max(...Array.from(e.options,o=>ctx.measureText(o.textContent).width)), room:e.clientWidth-parseFloat(s.paddingLeft)-parseFloat(s.paddingRight)-18};
    });
    assert(routeLabel.text<=routeLabel.room,'route label clipped: '+JSON.stringify(routeLabel));
    assert(!(await p.locator('#advice-note').innerText()).includes('сохранено'),'previous feedback after route change');
    const selectedModel=()=>p.locator('#advice-model').inputValue();
    assert((await selectedModel()).includes('nano-omni'),'default review model');
    await p.locator('#advice-purpose').selectOption('tests');
    assert((await selectedModel()).includes('super-vl'),'default test model');
    await p.locator('#advice-model').selectOption('nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free');
    await p.locator('#advice-purpose').selectOption('proposal');
    assert((await selectedModel()).includes('nano-omni'),'overwrote a manual model choice');
    await p.locator('#advice-purpose').selectOption('tests');
    assert(await p.locator('#advice-excerpt').inputValue()==='','free route retained private input');
    await p.locator('#advice-question').fill('Toy question');
    await p.locator('#advice-excerpt').fill('Toy snippet');
    await p.locator('#advice-go').click();
    await p.locator('#advice-note').filter({hasText:'публичность'}).waitFor();
    await p.locator('#advice-public').check();
    await p.locator('#advice-question').fill('Toy boundary');
    assert(!await p.locator('#advice-public').isChecked(),'edited prompt retained public consent');
    await p.locator('#advice-public').check();
    // Keep real preview generation. Simulate only the moving deadline of a different project's limit.
    let scope='model';
    await p.route('**/api/assist',async route=>{
      const response=await route.fetch(),json=await response.json();
      if(scope && json.route==='free'){
        json.cooldown={scope:scope==='both'?'model':scope,source:'retry_after',retry_after_secs:120,
          retry_at:new Date(Date.now()+120000).toISOString()};
        if(scope==='both') json.cooldown.free_retry_at=new Date(Date.now()+60000).toISOString();
      }
      await route.fulfill({response,json});
    });
    await p.locator('#advice-go').click();
    await p.locator('.advice-preview').filter({hasText:'Toy snippet'}).waitFor();
    assert((await p.locator('.advice-preview').innerText()).includes('тестовых случаев'),'wrong purpose');
    assert((await p.locator('#advice-body').innerText()).includes('nano-omni'),'wrong model');
    assert(await p.locator('#advice-dialog').evaluate(e=>e.scrollWidth<=e.clientWidth+1),'long model overflow');
    assert(!(await p.locator('.advice-preview').innerText()).includes('Review proposal'),'private fields leaked');

    await p.setViewportSize({width:1360,height:940});

    const notice=p.locator('#advice-body .advice-hint');
    assert(/Эта модель на паузе до .*\d\d:\d\d:\d\d/.test(await notice.innerText()),'missing local model deadline');
    const before=await p.evaluate(()=>navigator.clipboard.readText());
    const refresh=p.getByRole('button',{name:'Проверить паузу'});
    scope='both';
    await refresh.click();
    await p.locator('#advice-note').filter({hasText:'Пауза действует'}).waitFor();
    assert((await notice.innerText()).includes('Общая пауза до'),'missing shorter free deadline');
    scope='free';
    await refresh.click();
    await notice.filter({hasText:'Все бесплатные модели'}).waitFor();
    assert(await p.locator('#advice-dialog').evaluate(e=>e.scrollWidth<=e.clientWidth+1),'quota overflow');
    scope=null;
    await refresh.click();
    const copy=p.getByRole('button',{name:'Скопировать запрос',exact:true});
    await copy.waitFor();
    assert(await p.evaluate(()=>navigator.clipboard.readText())===before,'refresh wrote clipboard');
    scope='model';
    await copy.click();
    await refresh.waitFor();
    assert(await p.evaluate(()=>navigator.clipboard.readText())===before,'limit appeared while preview was open');
    scope=null;
    await refresh.click();
    await copy.click();
    await p.locator('#advice-note').filter({hasText:'Скопировано'}).waitFor();
    assert((await p.evaluate(()=>navigator.clipboard.readText())).includes('Toy snippet'),'copy after pause');
    await p.locator('#advice-close').click();
    assert(!errors.length,errors.join(','));
    return {results:'OK',widths,errors};
  }finally{await ctx.close()}
}
