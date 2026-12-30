(function (root, factory) {
  const api = factory(typeof module === 'object' && module.exports ? require('./avatar-gesture.js') : root.AvatarGesture);
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.Avatar = api;
})(typeof window === 'undefined' ? null : window, function (gestureApi) {
  'use strict';
  function reduceAvatar(previous, event) {
    const s = previous || {state:'idle', lastMessage:'', asks:[], badgeCount:0};
    let {state, lastMessage, asks} = s;
    let activity = {...s.activity};
    const value = event.payload || {};
    if (event.type === 'presence') activity.pending = !!event.active;
    if (event.type === 'voice-state') { activity.audio = value.state === 'speaking'; if (value.state === 'error') activity = {}; }
    if (event.type === 'conn-state' && value.state !== 'Conectado') activity = {};
    if (event.type === 'chat-event' || event.type === 'nova-push') {
      if (value.kind === 'started') Object.assign(activity, {pending:false, running:true, text:false, tool:false});
      if (value.kind === 'delta') { lastMessage = (s.streamId === value.chat_id && s.streamType === event.type ? lastMessage : '') + (value.text || ''); Object.assign(activity, {pending:false, running:true, tool:false}); if (value.text) activity.text = true; }
      if (value.kind === 'tool') Object.assign(activity, {pending:false, running:true, text:false, tool:true});
      if (value.kind === 'final') {
        lastMessage = value.aborted && !value.text ? 'Detenido' : (value.text || '');
        if (event.type === 'nova-push' && Array.isArray(value.asks)) {
          asks = asks.slice();
          for (const ask of value.asks) if (ask && Array.isArray(ask.options) && ask.options.length && Number.isSafeInteger(ask.attention_id) && !asks.some(a => a.attention_id === ask.attention_id)) asks.push(ask);
        }
        Object.assign(activity, {pending:false, running:false, text:false, tool:false});
      }
      if (value.kind === 'error' || value.kind === 'cancelled') { lastMessage = value.code === 'cancelled' || value.kind === 'cancelled' ? 'Detenido' : String(value.message || ''); activity = {}; }
    }
    if (event.type === 'attention-changed' && value.item && value.item.resolved_at != null) {
      asks = asks.filter(a => a.attention_id !== value.item.id);
    }
    state = gestureApi.gesture({...activity, attention:asks.length > 0});
    const chat = event.type === 'chat-event' || event.type === 'nova-push';
    return {state, lastMessage, asks, activity, badgeCount:asks.length, streamId:chat ? value.chat_id : s.streamId, streamType:chat ? event.type : s.streamType};
  }
  function stateLabel(state) {
    return 'Nova · ' + ({idle:'Reposo', thinking:'Pensando', speaking:'Respondiendo', attention:'Atención'}[state] || 'Reposo');
  }
  const SIZE = Object.freeze({balloonWidth:320, balloonMaxWidth:560, balloonPadding:32, slot:160, margin:20, gap:32, fallbackHeight:190, openMaxHeight:480, closedHeight:200, thinkingHeight:264});
  const ATTENTION_MODAL_SIZE = Object.freeze({width:380, height:480});
  function avatarGeometry(width, height, character, balloonHeight = SIZE.fallbackHeight, balloonWidth = SIZE.balloonWidth) {
    const slot = {x:width-SIZE.slot-SIZE.margin,y:height-SIZE.slot-SIZE.margin,width:SIZE.slot,height:SIZE.slot};
    const badge = {x:slot.x+132,y:slot.y+8,width:39,height:26};
    const icon = {x:slot.x+112,y:slot.y+8,width:18,height:34};
    const balloon = {x:slot.x+slot.width-balloonWidth,y:slot.y-SIZE.gap-balloonHeight,width:balloonWidth,height:balloonHeight};
    // Both faces are centred in the slot; stop above the hood or eye image.
    const tip = {x:slot.x+80,y:slot.y-6};
    const tail = {x:tip.x-20,y:balloon.y+balloon.height-3,width:40,height:tip.y-(balloon.y+balloon.height-3)};
    return {balloon,slot,badge,icon,tip,tail};
  }
  function contentSize(open, thinking, balloonHeight, balloonWidth = SIZE.balloonWidth) {
    return {width:open ? balloonWidth + SIZE.margin : SIZE.slot + SIZE.margin, height:open ? Math.min(SIZE.openMaxHeight, Math.ceil(SIZE.slot + SIZE.margin + SIZE.gap + balloonHeight)) : thinking ? SIZE.thinkingHeight : SIZE.closedHeight};
  }
  function badgeSvg(count) {
    const digits = ['111101101101111','010110010010111','111001111100111','111001111001111','101101111001001','111100111001111','111100111101111','111001001001001','111101111101111','111101111001111'];
    const chars=String(count), pixels=[];
    for (let i=0;i<chars.length;i++) for(let p=0;p<15;p++) if(digits[Number(chars[i])][p]==='1') pixels.push('<rect x="'+(10+i*4+p%3)+'" y="'+(1+Math.floor(p/3))+'" width="1" height="1"/>');
    return '<svg viewBox="0 0 '+(11+chars.length*4)+' 8" aria-hidden="true"><path d="M1 1h1v6H1zM2 1h5v1h1v3H7v1H2z"/>'+pixels.join('')+'</svg>';
  }
  function createController(transport) {
    const answers = new Map();
    return {
      send(text) { return transport.send(text); },
      async answer(ask, choice) {
        if (!ask.options.includes(choice)) return;
        const key = JSON.stringify([ask.node,ask.session,ask.question_id]);
        let entry = answers.get(key);
        if (!entry) { entry = {busy:false,answered:ask.answered === true,resolved:false,choice:ask.choice}; answers.set(key,entry); }
        if (ask.answered === true) { entry.answered = true; entry.choice = ask.choice; }
        if (entry.answered && choice !== entry.choice) throw new Error('La respuesta ya fue enviada');
        if (entry.resolved) return true;
        if (entry.busy) return false;
        entry.busy = true;
        try {
          if (!entry.answered) { await transport.answer(ask,choice); entry.answered = true; entry.choice = choice; ask.answered = true; ask.choice = choice; }
          await transport.resolve(ask); entry.resolved = true; return true;
        } finally { entry.busy = false; }
      }
    };
  }
  function mount(doc, transport) {
    const stage=doc.getElementById('stage'), avatar=doc.getElementById('avatar'), bubble=doc.getElementById('bubble'), message=doc.getElementById('message'), choices=doc.getElementById('choices'), badge=doc.getElementById('badge'), input=doc.getElementById('input'), feedback=doc.getElementById('feedback');
    const controller=createController(transport);
    const form=doc.getElementById('form'), caption=doc.createElement('span');
    caption.setAttribute('role','status'); form.append(caption);
    const turns=new Map(), ownIds=new Set();
    let lastVersion=-1, online=true, pairing=false, requestRefresh=()=>{};
    function controls() { input.disabled=!online || pairing; }
    function queueCaption() {
      const queued=[...turns.values()].filter(turn=>ownIds.has(turn.id) && turn.status==='queued').pop();
      caption.textContent=queued ? '⏳ en cola ('+queued.position+')' : '';
    }
    function upsert(value) {
      if (Number.isSafeInteger(value.version)) {
        if (value.version<=lastVersion) return false;
        if (lastVersion>=0 && value.version>lastVersion+1 && !Array.isArray(value.messages)) requestRefresh();
        lastVersion=value.version;
      }
      let matched=false;
      for (const message of value.messages || []) {
        if (typeof message.chat_id !== 'string' || !['user','assistant'].includes(message.role)) continue;
        let turn=turns.get(message.chat_id);
        if (!turn) { turn={id:message.chat_id}; turns.set(message.chat_id,turn); }
        if (message.role==='assistant') {
          if (message.local === true) ownIds.add(message.chat_id);
          if (['queued','running','done'].includes(message.status)) { turn.status=message.status; turn.position=message.position; }
          const error=(message.lines || []).filter(line=>line.kind==='error').map(line=>line.text).join('\n');
          turn.assistant=[message.text,error].filter(Boolean).join('\n');
          if (message.chat_id===value.chat_id) matched=true;
        }
      }
      if (typeof value.chat_id !== 'string') return true;
      let turn=turns.get(value.chat_id);
      if (!turn) { turn={id:value.chat_id}; turns.set(value.chat_id,turn); }
      if (value.kind==='queued') { turn.status='queued'; turn.position=value.position; }
      else if (value.kind==='started') turn.status='running';
      else if (value.kind==='delta') { turn.status='running'; if (!matched) turn.assistant=(turn.assistant || '')+(value.text || ''); }
      else if (value.kind==='final') { turn.status='done'; turn.assistant=value.aborted && !value.text ? 'Detenido' : (value.text || ''); }
      else if (value.kind==='error' || value.kind==='cancelled') { turn.status='done'; turn.assistant=value.code==='cancelled' || value.kind==='cancelled' ? 'Detenido' : String(value.message || ''); }
      queueCaption();
      return true;
    }
    let state=reduceAvatar(undefined,{}), character='linux-1', resizeTimer, lastSize='', desiredSize, inFlight=false, retryDelay=50, attentionOpen=false;
    const MAX_DEFERRED_PUSHES=100;
    let following=true, streaming=false, unread=0, deferred=[], awaitingAvatarClick=false;
    const replyStreams=new Set(), deferredAsks=new Set();
    function busy() { return !!(input.value || '').trim() || replyStreams.size>0; }
    function updateBadge() {
      state.badgeCount=state.asks.length+unread;
      if (state.badgeCount && state.state === 'idle') state.state='attention';
      if (!state.badgeCount && state.state === 'attention') state.state='idle';
    }
    function deferMessage(text, asks) {
      const ids=Array.isArray(asks) ? asks.filter(Boolean).map(ask=>ask.attention_id) : [];
      if (deferred.length === MAX_DEFERRED_PUSHES) {
        const dropped=deferred.shift();
        for (const id of dropped.asks) if (!deferred.some(item=>item.asks.includes(id))) deferredAsks.delete(id);
      }
      deferred.push({text,asks:ids});
      for (const id of ids) deferredAsks.add(id);
    }
    function showDeferred() {
      if (!deferred.length) return;
      const next=deferred.shift();
      state.lastMessage=next.text;
      for (const id of next.asks) if (!deferred.some(item=>item.asks.includes(id))) deferredAsks.delete(id);
    }
    function openBubble() { if (awaitingAvatarClick) return; bubble.hidden=false; showTail(true); avatar.setAttribute('aria-expanded','true'); }
    function flushDeferred() {
      if (busy() || !deferred.length) return;
      showDeferred();
      if (bubble.hidden) openBubble();
      updateBadge(); render();
    }
    input.addEventListener('input',flushDeferred);
    message.addEventListener('scroll',()=>{
      if (streaming && typeof window !== 'undefined' && window.Comic)
        following=window.Comic.shouldFollow(message.scrollTop,message.scrollHeight,message.clientHeight,true);
    });
    function requestSize(size) {
      if (!transport.resize) return;
      const key=size.width+','+size.height;
      if (!desiredSize || desiredSize.key !== key) { desiredSize={...size,key}; retryDelay=50; }
      clearTimeout(resizeTimer);
      if (!inFlight && key !== lastSize) resizeTimer=setTimeout(sendSize,30);
    }
    function sendSize() {
      if (inFlight || !desiredSize || desiredSize.key === lastSize) return;
      const sent=desiredSize; inFlight=true;
      Promise.resolve().then(()=>transport.resize(sent.width,sent.height)).then(()=>{
        lastSize=sent.key; retryDelay=50;
      },error=>{
        feedback.textContent=String(error);
        if (desiredSize.key === sent.key) { resizeTimer=setTimeout(sendSize,retryDelay); retryDelay=Math.min(retryDelay*2,2000); }
      }).finally(()=>{
        inFlight=false;
        if (desiredSize.key !== sent.key) { clearTimeout(resizeTimer); resizeTimer=setTimeout(sendSize,30); }
      });
    }
    function measuredWidth() {
      let width=SIZE.balloonWidth;
      for (const table of message.querySelectorAll('table')) {
        const oldWidth=table.style.width, oldWhiteSpace=table.style.whiteSpace, oldMaxWidth=table.style.maxWidth, oldLayout=table.style.tableLayout;
        table.style.width='max-content'; table.style.whiteSpace='nowrap'; table.style.maxWidth='none'; table.style.tableLayout='auto';
        width=Math.max(width,table.scrollWidth+SIZE.balloonPadding);
        table.style.width=oldWidth; table.style.whiteSpace=oldWhiteSpace; table.style.maxWidth=oldMaxWidth; table.style.tableLayout=oldLayout;
      }
      return Math.min(SIZE.balloonMaxWidth,Math.ceil(width));
    }
    function theme(value) {
      if (value === 'pablo' || value === 'gentleman') {
        character=value === 'pablo' ? 'linux-1' : value;
        try { localStorage.setItem('nova.avatar', character); } catch (_) {}
      } else {
        try { character=localStorage.getItem('nova.avatar') === 'gentleman' ? 'gentleman' : 'linux-1'; } catch (_) {}
      }
      stage.classList.toggle('gentle', character === 'gentleman');
      doc.getElementById('pablo').hidden=character !== 'linux-1';
      doc.getElementById('gentle').hidden=character !== 'gentleman';
      layout();
    }
    function layout() {
      const width=stage.clientWidth,height=stage.clientHeight;
      if (!width || !height) return;
      const balloonWidth=measuredWidth(), balloonHeight=bubble.offsetHeight || SIZE.fallbackHeight;
      const g=avatarGeometry(width,height,character,balloonHeight,balloonWidth), path=doc.getElementById('tail');
      const b=g.balloon, slot=g.slot;
      for (const [el,r] of [[avatar,slot],[badge,g.badge],[doc.getElementById('attention-icon'),g.icon]]) Object.assign(el.style,{left:r.x+'px',top:r.y+'px',width:r.width+'px',height:r.height+'px'});
      Object.assign(bubble.style,{left:b.x+'px',width:b.width+'px',bottom:(height-slot.y+SIZE.gap)+'px'});
      doc.getElementById('tails').setAttribute('viewBox',`0 0 ${width} ${height}`);
      const comic=typeof window !== 'undefined' && window.Comic;
      if (comic) {
        path.setAttribute('transform',`translate(${b.x} ${b.y})`);
        path.setAttribute('d',comic.balloonPath(b.width,b.height,'nova-above',{x:g.tip.x-b.x,y:g.tip.y-b.y},20));
      } else path.setAttribute('d',`M ${g.tip.x-20} ${b.y+b.height} L ${g.tip.x} ${g.tip.y} L ${g.tip.x+20} ${b.y+b.height} Z`);
      if (!attentionOpen) requestSize(contentSize(!bubble.hidden,state.state==='thinking',balloonHeight,balloonWidth));
    }
    function render() {
      stage.dataset.state=state.state;
      const status=doc.getElementById('avatar-status');
      if (status) status.textContent=state.state === 'thinking' ? 'Nova está pensando' : state.state === 'speaking' ? 'Nova está hablando' : '';
      if (typeof window !== 'undefined' && window.Comic) message.innerHTML=window.Comic.renderMarkdown(state.lastMessage);
      else message.textContent=state.lastMessage;
      doc.getElementById('bubble-title').textContent=stateLabel(state.state);
      badge.hidden=!state.badgeCount; badge.innerHTML=badgeSvg(state.badgeCount); badge.setAttribute('aria-label',state.badgeCount+' pendientes');
      choices.replaceChildren();
      for (const ask of state.asks) {
        if (deferredAsks.has(ask.attention_id)) continue;
        const question=ask.question;
        const rich=ask.options.some(option=>typeof option === 'string' && /^\[(?: |x)\] /i.test(option)) || (question && (question.multi || (Array.isArray(question.following) && question.following.length) || (Array.isArray(question.descriptions) && question.descriptions.some(Boolean))));
        if (rich && !ask.answered) {
          const title=doc.createElement('span'); title.textContent=ask.title || ''; choices.append(title);
          const button=doc.createElement('button'); button.type='button'; button.textContent='Responder…';
          button.addEventListener('click',()=>{ if (typeof window !== 'undefined' && window.openAttentionItem) window.openAttentionItem(ask.attention_id); else { const badge=doc.getElementById('attention-badge'); if (badge) badge.click(); } });
          choices.append(button);
          continue;
        }
        if (ask.answered) {
          const accepted=doc.createElement('span'); accepted.textContent='Respuesta: '+ask.choice; choices.append(accepted);
        }
        for (const choice of ask.answered ? [ask.choice] : ask.options) {
          const button=doc.createElement('button'); button.type='button'; button.textContent=ask.answered ? 'Reintentar resolución' : choice;
          button.addEventListener('click',async()=>{button.disabled=true;feedback.textContent='';try {if (await controller.answer(ask,choice)) state=reduceAvatar(state,{type:'attention-changed',payload:{item:{id:ask.attention_id,resolved_at:Date.now()}}});} catch(error) {feedback.textContent=String(error);} finally {button.disabled=false;updateBadge();render();}});
          choices.append(button);
        }
      }
      layout();
    }
    function showTail(show) { const svg=doc.getElementById('tails'); if(show) svg.removeAttribute('hidden'); else svg.setAttribute('hidden',''); }
    let pointer=null, suppressDragClick=false;
    avatar.addEventListener('pointerdown',e=>{
      if (e.button!==0 || !e.isPrimary) return;
      suppressDragClick=false;
      pointer={id:e.pointerId,x:e.clientX,y:e.clientY,dragged:false};
    });
    doc.addEventListener('pointermove',e=>{
      if (!pointer || pointer.id!==e.pointerId || pointer.dragged || !transport.startDragging) return;
      if (Math.hypot(e.clientX-pointer.x,e.clientY-pointer.y)<6) return;
      pointer.dragged=true; suppressDragClick=true;
      try { Promise.resolve(transport.startDragging()).catch(error=>{feedback.textContent=String(error);}); }
      catch (error) { feedback.textContent=String(error); }
    });
    doc.addEventListener('pointerup',e=>{if(pointer && pointer.id===e.pointerId) pointer=null;});
    doc.addEventListener('pointercancel',e=>{if(pointer && pointer.id===e.pointerId) {pointer=null; suppressDragClick=false;}});
    avatar.addEventListener('click',e=>{if(suppressDragClick && e && e.detail!==0){suppressDragClick=false;e.preventDefault();e.stopPropagation();return;}suppressDragClick=false;awaitingAvatarClick=false;bubble.hidden=!bubble.hidden;showTail(!bubble.hidden);avatar.setAttribute('aria-expanded',String(!bubble.hidden));if(!bubble.hidden){showDeferred();unread=0;updateBadge();render();input.focus();}else layout();});
    doc.getElementById('open-main').addEventListener('click',async()=>{feedback.textContent='';try{await transport.openMain();}catch(error){feedback.textContent=String(error);}});
    form.addEventListener('submit',async e=>{e.preventDefault();const text=input.value.trim();if(!text || input.disabled)return;feedback.textContent='';state=reduceAvatar(state,{type:'presence',active:true});render();try{const id=await controller.send(text);if(typeof id==='string') ownIds.add(id);queueCaption();if(input.value.trim()===text)input.value='';flushDeferred();}catch(error){state=reduceAvatar(state,{type:'presence',active:false});render();feedback.textContent=String(error);}});
    doc.addEventListener('contextmenu',e=>e.preventDefault()); doc.addEventListener('dragstart',e=>e.preventDefault());
    doc.addEventListener('wheel',e=>{if(e.ctrlKey)e.preventDefault();},{passive:false});
    doc.addEventListener('keydown',e=>{const key=e.key.toLowerCase();if(key==='escape'&&!bubble.hidden){bubble.hidden=true;showTail(false);avatar.setAttribute('aria-expanded','false');layout();avatar.focus();}if(key==='f5'||key==='f12'||(e.ctrlKey&&(['r','p','f','+','-','=','0'].includes(key)||(e.shiftKey&&['i','j','c'].includes(key)))))e.preventDefault();});
    if (typeof window !== 'undefined') {
      window.addEventListener('storage',e=>{if(e.key==='nova.avatar')theme();});
      window.addEventListener('attention-modal',e=>{
        attentionOpen=e.detail.open;
        if(attentionOpen) { bubble.hidden=true; showTail(false); avatar.setAttribute('aria-expanded','false'); requestSize(ATTENTION_MODAL_SIZE); }
        else { lastSize=''; layout(); }
      });
    }
    if (typeof ResizeObserver !== 'undefined') { const observer=new ResizeObserver(layout); observer.observe(stage); observer.observe(bubble); }
    theme();render();
    return {setRefresh(callback){requestRefresh=callback;},resetSnapshot(){state=reduceAvatar(undefined,{}); turns.clear(); ownIds.clear(); queueCaption(); lastVersion=-1; streaming=false; replyStreams.clear(); updateBadge(); render();},snapshotVersion(version){if(Number.isSafeInteger(version)) lastVersion=version;},snapshotPush(payload){
      if (payload.kind !== 'final') return;
      if (!Array.isArray(payload.asks) || !payload.asks.length) unread++;
      if (busy()) {
        deferMessage(payload.text || '',payload.asks);
      } else if (bubble.hidden) {
        openBubble();
      }
      updateBadge(); render();
    },dispatch(event){
      const payload=event.payload || {};
      if (event.type === 'style-changed') { theme(payload.avatar); return; }
      if (event.type === 'widget-visible') { awaitingAvatarClick=true; bubble.hidden=true; showTail(false); avatar.setAttribute('aria-expanded','false'); layout(); return; }
      if (event.type === 'main-visible') { unread=0; deferred=[]; deferredAsks.clear(); updateBadge(); render(); return; }
      if (event.type === 'conn-state') { online=payload.state==='Conectado'; controls(); }
      if (event.type === 'pairing') { pairing=!!payload.active; controls(); }
      if (event.type === 'chat-event' && !upsert(payload)) return;
      if (event.type === 'nova-push' && Number.isSafeInteger(payload.version)) {
        if (payload.version<=lastVersion) return;
        lastVersion=payload.version;
      }
      const push=event.type === 'nova-push' && !event.snapshot;
      const deferPush=push && busy();
      if (deferPush && payload.kind !== 'final') return;
      const chat=event.type === 'chat-event' || event.type === 'nova-push';
      const delta=chat && payload.kind === 'delta';
      if (delta && (!streaming || state.streamId !== payload.chat_id || state.streamType !== event.type)) following=true;
      const scrollToBottom=following && (delta || (streaming && chat && payload.kind === 'final'));
      if (chat && (delta || payload.kind === 'final' || payload.kind === 'error' || payload.kind === 'cancelled')) streaming=delta;
      const top=message.scrollTop;
      if (event.type === 'chat-event') {
        if (payload.kind === 'delta' || payload.kind === 'tool') replyStreams.add(payload.chat_id);
        if (payload.kind === 'final' || payload.kind === 'error' || payload.kind === 'cancelled') replyStreams.delete(payload.chat_id);
      }
      const previous=state;
      state=reduceAvatar(state,event);
      const newAsks=state.asks.filter(ask=>!previous.asks.includes(ask));
      if (newAsks.length && transport.listAttention) {
        Promise.resolve().then(()=>transport.listAttention()).then(result=>{
          for (const ask of newAsks) {
            if (!state.asks.includes(ask)) continue;
            const item=(result.items || []).find(item=>item.id === ask.attention_id && item.question_id === ask.question_id);
            if (item && item.question) ask.question=item.question;
          }
          render();
        }).catch(()=>{});
      }
      if (event.type === 'chat-event' && typeof payload.chat_id === 'string') {
        const latest=['final','error','cancelled'].includes(payload.kind) ? turns.get(payload.chat_id) : [...turns.values()].filter(turn=>turn.assistant !== undefined).pop();
        if (latest) state.lastMessage=latest.assistant;
      }
      if (push && payload.kind === 'final') {
        if (!Array.isArray(payload.asks) || !payload.asks.length) unread++;
        if (deferPush) {
          deferMessage(state.lastMessage,payload.asks);
          state.lastMessage=previous.lastMessage;
          state.activity=previous.activity;
          state.state=previous.state;
          state.streamId=previous.streamId; state.streamType=previous.streamType;
        } else if (bubble.hidden) {
          openBubble();
        }
      }
      if (event.type === 'chat-event' && !event.snapshot && bubble.hidden && (payload.kind === 'final' || payload.kind === 'error')) {
        unread++;
        if (busy() || deferred.length) {
          deferMessage(state.lastMessage,[]);
          state.lastMessage=previous.lastMessage;
          state.streamId=previous.streamId; state.streamType=previous.streamType;
        } else openBubble();
      }
      if (event.type === 'chat-event' && !busy() && deferred.length && (payload.kind === 'final' || payload.kind === 'error' || payload.kind === 'cancelled')) {
        showDeferred();
        if (bubble.hidden) openBubble();
      }
      updateBadge();
      render();
      if (scrollToBottom) message.scrollTop=message.scrollHeight;
      else if (chat && (delta || payload.kind === 'final')) message.scrollTop=top;
    },getState(){return state;}};
  }
  return {reduceAvatar,avatarGeometry,contentSize,createController,stateLabel,mount};
});
