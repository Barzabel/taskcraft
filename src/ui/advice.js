'use strict';
window.TaskCraftAdvice = function ({$, h, postJson, projectFocus, fmtDateTime}) {
  const dialog = $('advice-dialog');
  let generation = 0;
  const labels = {counterexample:'Контрпример', none:'В этом фрагменте ошибок не найдено', unknown:'Недостаточно данных', proposal:'Предложение'};
  const purposes = {review:'Второе мнение', tests:'Примеры тестов', triage:'Разбор данных', proposal:'Небольшая правка'};
  function open(project, id) {
    const current = ++generation;
    const active = () => current === generation && dialog.open;
    const request = data => postJson('/api/assist', {project, id, ...data});
    const message = $('advice-note');
    const body = $('advice-body');
    const button = $('advice-go');
    const option = (value, text) => h('option', {value, text});
    const route = h('select', {class:'input', id:'advice-route'},
      option('subscription','Qwen Code · подписка'),
      option('free','OpenRouter · бесплатно'),
      option('paid','OpenRouter · платно'));
    const purpose = h('select', {class:'input', id:'advice-purpose'},
      ...Object.entries(purposes).map(([v,t]) => option(v,t)));
    const model = h('select', {class:'input', id:'advice-model'},
      option('nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free','Nano Omni · ревью и поля'),
      option('nvidia/nemotron-3.5-super-vl:free','Super VL · тесты и правки'),
      option('liquid/lfm-3-1.7b:free','LFM 3 · поля'),
      option('recursive/flint-v1.1:free','Flint · ревью'),
      option('particle-ai/particle-1:free','Particle · правка'),
      option('openrouter/free','Случайная модель'));
    const modelLabel = h('label',{},'Бесплатная модель',model);
    const paid = h('select', {class:'input', id:'advice-paid'},
      option('default','DeepSeek Flash'),
      option('balanced','Авто · баланс'),
      option('cost','Авто · экономия'),
      option('speed','Авто · скорость'),
      option('deepseek/deepseek-v4.1-flash-1214','DeepSeek Flash · low'),
      option('mistralai/mistral-5-nano','Mistral 5 Nano · low'));
    const paidLabel = h('label',{},'Платная модель',paid);
    const paidOptions = () => {
      if (route.value !== 'paid' || paid.value === 'default') return {};
      return paid.value.includes('/') ? {model:paid.value, reasoning_effort:'low'} :
        {model:'auto', priority:paid.value};
    };
    const shortName = m => m === 'mistralai/mistral-5-nano' ? 'Mistral 5 Nano' : 'DeepSeek Flash';
    function selectionView(packet) {
      const s = packet.selection;
      const chosen = s.candidates.find(c => c.model === packet.model);
      const short = shortName(packet.model);
      const why = s.candidates.some(c => !c.eligible) ? 'Выше оценка качества.' : {
        cost:'Ниже оценка расходов на один верный ответ.',
        speed:'Меньше времени на один верный ответ.',
        balanced:'Лучше соотношение времени и цены за верный ответ.'
      }[s.priority];
      const stats = c => {
        const sample = c.verified ? 'Прошли локальную проверку ' + c.passed + ' из ' + c.verified :
          'Локальных проверок нет';
        const prior = c.prior_attempts ? 'в опыте ' + c.prior_successes + ' из ' + c.prior_attempts :
          'начальная оценка одинакова';
        const failures = c.unusable ? '. Непригодных ответов — ' + c.unusable : '';
        return h('p',{class:'advice-hint',text:shortName(c.model) + '. ' + sample + ', ' + prior + failures +
          '. Прогноз на вызов — ' + c.estimated_microusd + ' мк$, ' +
          (c.estimated_ms/1000).toLocaleString('ru-RU',{maximumFractionDigits:2}) + ' с.'});
      };
      return h('div',{id:'advice-selection'}, h('strong',{text:short}),
        h('p',{class:'advice-hint',text:why + ' Оценка на вызов — ' + chosen.estimated_microusd +
          ' мк$. Резерв — ' + packet.max_microusd.toLocaleString('ru-RU') + ' мк$.'}),
        h('details',{},h('summary',{text:'Сравнить модели'}),s.candidates.map(stats),
          h('p',{class:'advice-hint',text:'Миллион микродолларов равен 1 USD. Цена зависит от длины запроса и ответа.'})));
    }
    const question = h('textarea', {class:'input', id:'advice-question', rows:2, required:true, maxlength:1200,
      placeholder:'Какой минимальный вход нарушает условие?'});
    const excerpt = h('textarea', {class:'input', id:'advice-excerpt', rows:4, required:true, maxlength:6000,
      placeholder:'Вставьте условие и нужные строки без секретов.'});
    const check = h('input', {type:'checkbox', id:'advice-public'});
    const consent = h('label', {class:'advice-confirm'}, check, 'Я проверил, что оба поля содержат только публичные или учебные данные.');
    const hint = h('p', {class:'advice-hint'});
    const history = h('details', {}, h('summary', {text:'Последние мнения об этой задаче'}));
    const list = h('div', {class:'advice-list'});
    history.append(list);
    const input = h('div',{class:'source-inputs'},h('label',{},'Поручение',purpose),
      h('label',{},'Кому передать',route),modelLabel,paidLabel,hint,
      h('label',{},'Вопрос или условие',question),h('label',{},'Фрагмент',excerpt),consent,history);
    const stamp = () => ({route:route.value, purpose:purpose.value, question:question.value, excerpt:excerpt.value,
      public:check.checked, ...(route.value === 'free' ? {model:model.value} : paidOptions())});
    let busy = false;
    const failed = e => { if (active()) message.textContent = e.status ? e.message : 'Запрос не выполнен. Проверьте соединение с доской.'; };
    function form() {
      body.replaceChildren(input);
      button.textContent = 'Подготовить';
      button.onclick = preview;
      message.textContent = 'Доска не отправляет запросы моделям.';
      body.scrollTop = 0;
    }
    function routeHint() {
      consent.hidden = route.value !== 'free';
      modelLabel.hidden = consent.hidden;
      paidLabel.hidden = route.value !== 'paid';
      check.checked = false;
      hint.textContent = route.value === 'free' ?
        'Передаются только два поля ниже. Уберите реальные названия, пути, код проекта и данные клиентов.' :
        'К вопросу и фрагменту добавятся цель и критерий задачи. Комментарии и выводы автора не передаются.';
    }
    route.onchange = () => {
      if (route.value === 'free') question.value = excerpt.value = '';
      message.textContent = 'Доска не отправляет запросы моделям.';
      routeHint();
    };
    for (const field of [model, paid, purpose, question, excerpt]) {
      field.addEventListener('input', () => {
        check.checked = false;
        message.textContent = 'Доска не отправляет запросы моделям.';
      });
    }
    let manualModel = false;
    model.onchange = () => { manualModel = true; };
    purpose.onchange = () => {
      if (!manualModel) {
        model.value = ['review','triage'].includes(purpose.value)
          ? 'nvidia/nemotron-3-nano-omni-30b-a3b-reasoning:free'
          : 'nvidia/nemotron-3.5-super-vl:free';
      }
      question.placeholder = {
        review:'Какой минимальный вход нарушает условие?',
        tests:'Какие граничные значения проверить?',
        triage:'Какие поля извлечь из примера?',
        proposal:'Как исправить одно условие?'
      }[purpose.value];
    };
    function verification(r) {
      if (!r.measurement) return null;
      if (r.verification) {
        const result = r.verification.passed ? 'Ответ подтверждён' : 'Ответ отклонён';
        return h('div',{}, h('strong',{text:result}), h('p',{text:r.verification.evidence}));
      }
      if (!r.current) return h('p',{text:'Версия задачи изменилась. Проверка недоступна.'});
      const method = h('select',{class:'input'},option('test','Тест'),option('inspection','Ручная проверка'));
      const proof = h('textarea',{class:'input',rows:2,required:true,maxlength:1200,
        placeholder:'Как проверили и что получили? Без секретов.'});
      const accept = h('button',{class:'btn btn-quiet',type:'button',text:'Подтвердить ответ',disabled:r.reply.verdict==='unknown'});
      const reject = h('button',{class:'btn btn-quiet',type:'button',text:'Отклонить'});
      const form = h('div',{class:'advice-grade'},h('strong',{text:'Ответ ждёт проверки'}),
        h('label',{},'Способ проверки',method),h('label',{},'Результат проверки',proof),
        h('div',{class:'advice-buttons'},accept,reject));
      async function record(passed) {
        if (busy || !proof.reportValidity()) return;
        const evidence = proof.value.trim();
        if (!evidence || evidence===r.reply.check.trim() || evidence===r.reply.evidence.trim()) {
          message.textContent='Укажите собственный результат проверки.'; proof.focus(); return;
        }
        busy = button.disabled = accept.disabled = reject.disabled = true;
        try {
          const check = {method:method.value,passed,evidence};
          const result = await request({action:'verify',packet:r.packet,verification:check});
          if (!active()) return;
          message.textContent = result.usable ? 'Проверка записана. Приёмка задачи не изменилась.' :
            'Ответ отклонён. Можно подготовить новое поручение.';
          await loadHistory();
        } catch(e) {failed(e);}
        finally {
          if (active()) {
            busy = button.disabled = reject.disabled = false;
            accept.disabled = r.reply.verdict==='unknown';
          }
        }
      }
      accept.onclick = () => record(true);
      reject.onclick = () => record(false);
      return form;
    }
    let historyVersion = 0;
    async function loadHistory() {
      const version = ++historyVersion;
      if (!history.open || !active()) return;
      list.textContent = 'Сверяю снимок…';
      try {
        const {items} = await request({action:'history'});
        if (!active() || historyVersion!==version) return;
        list.replaceChildren(...items.map(r => h('article',{},
          h('strong',{text:(r.current ? '' : 'Снимок устарел · ') + labels[r.reply.verdict]}),
          h('div', {class:'advice-hint', text:purposes[r.purpose] + ' · ' + (r.actual || r.model) + ' · ' + fmtDateTime(r.at)}),
          h('p',{text:r.reply.evidence}),h('p',{text:'Проверить · ' + r.reply.check}),verification(r))));
        if (!items.length) list.textContent = 'Сохранённых мнений пока нет.';
      } catch (e) { if (active() && historyVersion===version) {list.textContent = ''; failed(e);} }
    }
    history.ontoggle = loadHistory;
    async function preview() {
      if (busy) return;
      if (!question.reportValidity() || !excerpt.reportValidity()) return;
      if (route.value === 'free' && !check.checked) {
        message.textContent = 'Сначала проверьте публичность обоих полей.'; check.focus(); return;
      }
      busy = button.disabled = true;
      const item = stamp();
      try {
        const packet = await request({...item, action:'prepare'});
        if (!active() || JSON.stringify(stamp()) !== JSON.stringify(item)) return;
        const text = h('pre', {class:'advice-preview', text:packet.text, tabindex:0});
        const notice = h('p',{class:'advice-hint','aria-live':'polite'});
        const copy = h('button', {class:'btn btn-quiet', type:'button'});
        const back = h('button', {class:'link-action', type:'button'});
        let paused = false;
        function deadline(iso) {
          const until = new Date(Math.ceil(Date.parse(iso) / 1000) * 1000);
          return fmtDateTime(until) + ':' + String(until.getSeconds()).padStart(2,'0');
        }
        function availability(wait) {
          paused = !!wait;
          copy.textContent = paused ? 'Проверить паузу' : 'Скопировать запрос';
          back.textContent = paused ? 'Изменить выбор' : 'Изменить вопрос';
          if (paused) {
            const time = deadline(wait.retry_at);
            notice.textContent = wait.scope === 'free' ?
              'Все бесплатные модели на паузе до ' + time + '.' :
              'Эта модель на паузе до ' + time + '. ' + (wait.free_retry_at ?
                'Общая пауза до ' + deadline(wait.free_retry_at) + '.' : 'Можно выбрать другую.');
          } else {
            notice.textContent = packet.manual ?
              'Вставьте текст вручную в отдельный сеанс Qwen Code по подписке.' :
              'Проверьте получателя и текст. Вызов модели выполняется отдельно.';
          }
        }
        availability(packet.cooldown);
        back.onclick = form;
        if (packet.selection) {
          const pending = packet.selection.pending_packet;
          const json = JSON.stringify({...item,action:'prepare'});
          notice.textContent = pending ?
            'Сначала проверьте предыдущий ответ в истории этой задачи.' :
            'Доска ничего не отправляет. Сверьте текст и модель, затем передайте JSON команде agent send через стандартный ввод.';
          const token = h('details',{},h('summary',{text:'Параметры для CLI'}),
            h('p',{class:'advice-hint',text:packet.model + ' · low · ' + packet.max_tokens + ' токенов'}),
            h('code',{class:'advice-token',text:'--confirm ' + packet.packet}),
            h('pre',{class:'advice-preview',text:json,tabindex:0}));
          copy.textContent = 'Скопировать JSON';
          copy.disabled = !!pending;
          copy.onclick = async () => {
            if (busy) return;
            busy = copy.disabled = button.disabled = true;
            try {
              const fresh = await request({...item,action:'prepare'});
              if (!active() || !copy.isConnected) return;
              if (fresh.packet !== packet.packet || fresh.selection.pending_packet) {
                message.textContent='Выбор изменился или ожидается проверка. Подготовьте запрос ещё раз.';
                return;
              }
              await navigator.clipboard.writeText(json);
              if (active()) message.textContent='JSON скопирован. Параметр --confirm указан в раскрываемом блоке.';
            } catch (e) {
              if (e.status) failed(e);
              else if (active()) {token.open=true; message.textContent='Скопируйте JSON вручную.';}
            } finally { if(active()) busy = copy.disabled = button.disabled = false; }
          };
          body.replaceChildren(selectionView(packet),notice,text,token,h('div',{class:'advice-buttons'},copy,back));
          message.textContent='После отправки проверьте результат в истории.';
          button.textContent='К истории';
          button.onclick=()=>{
            form();
            if (history.open) loadHistory(); else history.open=true;
            history.scrollIntoView({block:'nearest'});
          };
          body.scrollTop=0;
          (pending ? button : copy).focus();
          return;
        }
        const reply = h('textarea', {class:'input', rows:4, id:'advice-reply', maxlength:7600,
          placeholder:'{"verdict":"unknown","evidence":"…","check":"…"}', required:true});
        copy.onclick = async () => {
          if (busy) return;
          busy = button.disabled = true;
          try {
            const fresh = await request({...item, action:'prepare'});
            if (!active() || !copy.isConnected) return;
            if (fresh.packet !== packet.packet) {message.textContent = 'Снимок устарел. Подготовьте новый запрос.'; return;}
            if (paused || fresh.cooldown) {
              availability(fresh.cooldown);
              message.textContent = paused ? 'Пауза действует. Запрос не скопирован.' :
                'Пауза закончилась. Можно скопировать запрос.';
              return;
            }
            try {
              await navigator.clipboard.writeText(packet.text);
              if (active()) message.textContent = 'Скопировано. Откройте отдельный сеанс без истории обсуждения.';
            } catch {
              if (active()) {text.focus(); message.textContent = 'Скопируйте текст вручную.';}
            }
          } catch (e) {failed(e);}
          finally {if (active()) busy = button.disabled = false;}
        };
        body.replaceChildren(h('strong',{text:packet.model}), notice, text,
          h('div',{class:'advice-buttons'}, copy,back), h('label',{},'Ответ модели в формате JSON',reply));
        body.scrollTop = 0;
        message.textContent = 'Ответ будет сохранён локально. Статус и приёмка останутся прежними.';
        button.textContent = 'Сохранить мнение';
        button.onclick = async () => {
          if (busy || !reply.reportValidity()) return;
          let answer;
          try {answer = JSON.parse(reply.value);}
          catch {message.textContent = 'Нужен один объект JSON без разметки.'; return;}
          busy = button.disabled = true;
          back.disabled = true;
          try {
            const result = await request({...item,action:'save',packet:packet.packet,reply:answer});
            if (!active()) return;
            history.open = false;
            form();
            message.textContent = result.replay ? 'Это мнение уже есть в журнале.' : 'Мнение сохранено. Проверьте пример самостоятельно.';
            history.open = true;
            history.scrollIntoView({block:'nearest'});
          } catch (e) {failed(e);}
          finally { if (active()) busy = button.disabled = back.disabled = false; }
        };
        copy.focus();
      } catch (e) {failed(e);}
      finally {if (active()) busy = button.disabled = false;}
    }
    routeHint();
    form();
    $('advice-title').textContent = 'Второе мнение · ' + project + ' #' + id;
    button.disabled = false;
    dialog.showModal();
  }
  $('advice-close').onclick = () => dialog.close();
  dialog.addEventListener('close', () => {
    generation++;
    $('advice-body').replaceChildren();
    $('advice-go').onclick = null;
  });
  return { tools(project, id) {
    const continuation = h('button',{type:'button',class:'btn btn-quiet',text:'Для Codex'});
    continuation.onclick = () => projectFocus.open(project,id);
    const opinion = h('button',{type:'button',class:'btn btn-quiet',id:'open-advice',text:'Второе мнение'});
    opinion.onclick=()=>open(project,id);
    return h('div',{class:'advice-buttons'}, continuation, opinion);
  }};
};
