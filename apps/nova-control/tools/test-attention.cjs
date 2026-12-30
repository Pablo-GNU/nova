const assert = require('node:assert/strict');
const {create} = require('../dist/attention.js');
const fs = require('node:fs');
const path = require('node:path');
const html = fs.readFileSync(path.join(__dirname, '../dist/index.html'), 'utf8');
const css = fs.readFileSync(path.join(__dirname, '../dist/app.css'), 'utf8');
assert.match(html, /<nav class="conversation-actions"[^>]*>\s*<button id="attention-badge"[^>]*hidden>/);
assert.match(html, /id="attention-dialog" class="attention-overlay mobile-sheet"/);
assert.match(css, /\.platform-mobile[^\n]*#attention-badge[^\n]*min-width:\s*44px/);
const attentionCss = fs.readFileSync(path.join(__dirname, '../dist/attention.css'), 'utf8');
const attentionView = fs.readFileSync(path.join(__dirname, '../dist/attention.js'), 'utf8');
assert.match(attentionView, /detail\.textContent\s*=\s*item\.detail\s*\|\|\s*item\.title[\s\S]*?row\.append\(detail\)/);
assert.match(attentionCss, /#attention-items\s*>\s*section\s*>\s*strong\s*\+\s*p\s*\{(?=[^}]*white-space\s*:\s*pre-line)(?=[^}]*overflow-wrap\s*:\s*anywhere)[^}]*\}/);
assert.match(attentionCss, /\.skill-confirm-detail\s*\{(?=[^}]*max-height\s*:)(?=[^}]*overflow-y\s*:\s*auto)(?=[^}]*white-space\s*:\s*pre-wrap)(?=[^}]*overflow-wrap\s*:\s*anywhere)[^}]*\}/);
(async () => {
  const item = {id: 7, kind:'needs_you', node: 'n', session: 's', detail: 'Question?', options: ['yes', 'no']};
  let snapshot = [item];
  const stale = create({list: async () => ({items:snapshot}), answer: async () => { throw 'core error "invalid": that question was answered or replaced; read the session'; }});
  await stale.refresh(); snapshot = [{...item,id:8}];
  await stale.answer(7, 'yes');
  assert.deepEqual(stale.state().items.map(i=>i.id), [8]);
  assert.equal(stale.state().message, 'Esa pregunta ya cambió; te muestro la actual.');
  assert.equal(stale.state().error, '');
  snapshot = []; stale.open(); await new Promise(resolve=>setImmediate(resolve));
  assert.equal(stale.state().count, 0);
  const offline = create({list:async()=>({items:[item,{...item,id:8}]}), answer:async()=>{throw 'core error "offline": node laptop is offline';}});
  await offline.refresh(); await offline.answer(7,'yes');
  assert.equal(offline.state().errors.get(7),'El equipo laptop no está conectado; no se pudo enviar tu respuesta.');
  assert.equal(offline.state().errors.has(8),false);
  offline.changed({resolved_ids:[7]}); assert.equal(offline.state().errors.has(7),false);
  await offline.refresh(); await offline.answer(7,'yes'); await offline.refresh();
  assert.equal(offline.state().errors.get(7),'El equipo laptop no está conectado; no se pudo enviar tu respuesta.');
  offline.changed({resolved_ids:[7]}); assert.equal(offline.state().errors.has(7),false);
  let listedErrors=[item], failAnswer, failDismiss;
  const races=create({list:async()=>({items:listedErrors}), answer:()=>new Promise((_,reject)=>{failAnswer=reject;}), dismiss:()=>new Promise((_,reject)=>{failDismiss=reject;})});
  await races.refresh(); const pendingAnswer=races.answer(7,'yes'); races.changed({resolved_ids:[7]});
  failAnswer('core error "offline": node laptop is offline'); await pendingAnswer;
  assert.equal(races.state().error,'El equipo laptop no está conectado; no se pudo enviar tu respuesta.');
  const notice={id:10,kind:'finished'}; listedErrors=[notice]; await races.refresh();
  const pendingDismiss=races.dismiss(10); failDismiss('core error "offline": node laptop is offline'); await pendingDismiss;
  assert.equal(races.state().errors.get(10),'El equipo laptop no está conectado; no se pudo descartar el aviso.');
  await races.refresh(); assert.equal(races.state().errors.has(10),true);
  const missingDismiss=races.dismiss(10); races.changed({resolved_ids:[10]}); failDismiss('core error "offline": node laptop is offline'); await missingDismiss;
  assert.equal(races.state().error,'El equipo laptop no está conectado; no se pudo descartar el aviso.');
  listedErrors=[notice]; await races.refresh(); const failAgain=races.dismiss(10); failDismiss('failure'); await failAgain;
  listedErrors=[]; await races.refresh(); assert.equal(races.state().errors.size,0);
  let reject = true, calls = [];
  const view = create({list: async () => ({items:[item]}), answer: async (id, value) => { calls.push([id,value]); if (reject) throw Error('failed'); }});
  await view.refresh();
  assert.equal(view.state().count, 1);
  view.open(); assert.equal(view.state().open, true);
  view.close(); assert.equal(view.state().open, false); assert.deepEqual(calls, []);
  view.open(); await view.answer(7, 'yes');
  assert.equal(view.state().count, 1); assert.match(view.state().errors.get(7), /failed/);
  reject = false; await view.answer(7, 'yes');
  assert.equal(view.state().count, 0); assert.match(view.state().message, /respondida/i);
  assert.deepEqual(calls, [[7,'yes'], [7,'yes']]);
  await view.refresh(); view.changed({resolved_ids:[7]});
  assert.equal(view.state().count, 0); assert.equal(view.state().open, true);
  class Element {
    constructor(tag = '') { this.tag=tag; this.children=[]; this.handlers={}; this.hidden=true; this.textContent=''; this.value=''; }
    addEventListener(type, cb) { this.handlers[type]=cb; }
    removeEventListener(type, cb) { if (this.handlers[type] === cb) delete this.handlers[type]; }
    setAttribute() {}
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this.children=children; }
    querySelector() { return null; }
  }
  const elements=Object.fromEntries(['attention-badge','attention-dialog','attention-close','attention-items','attention-status'].map(id=>[id,new Element()]));
  const docHandlers={};
  const doc={getElementById:id=>elements[id],createElement:tag=>new Element(tag),addEventListener(type, cb){docHandlers[type]=cb;},activeElement:null,hidden:false,documentElement:{classList:{contains:name=>name==='platform-mobile'}}};
  const makeForm=()=>{ const form=new Element(), input=new Element(), button=new Element(); input.focus=()=>{doc.activeElement=input;}; input.setSelectionRange=(start,end,direction)=>{input.selectionStart=start;input.selectionEnd=end;input.selectionDirection=direction;}; form.querySelector=selector=>selector==='input'?input:button; return form; };
  elements['attention-free-text']={content:{firstElementChild:{cloneNode:makeForm}}};
  const handlers={}, sent=[]; let fails=true, listed=[item], listCalls=0;
  const sentinelItem = {...item, options:['Type something.', 'TYPE YOUR ANSWER', 'type something', 'Escribe tu respuesta', 'yes']};
  const mounted=await require('../dist/attention.js').mount(doc, {list: async()=>{listCalls++;return {items:listed};}, answer: async(id,value)=>{sent.push([id,value]);if(fails)throw Error('refused');}}, async(type,cb)=>{handlers[type]=cb;});
  for (const [session, kind, title, expected] of [
    ['nova.skill.confirm:abcd', 'needs_you', 'Nova propone aprender «resumen-semanal»', 'Nova propone aprender «resumen-semanal»'],
    ['nova.secret.confirm:abcd', 'needs_you', 'Guardar secreto', 'Guardar secreto'],
    ['nova.skill.confirm:abcd', 'needs_you', '', 'Nova pide tu permiso'],
    ['nova.secret.confirm:abcd', 'needs_you', undefined, 'Nova pide tu permiso'],
    ['nova.skill.confirm:abcd', 'finished', 'Título', 'core / nova.skill.confirm:abcd'],
    ['nova.other:abcd', 'needs_you', 'Título', 'core / nova.other:abcd'],
  ]) {
    handlers['attention-changed']({payload:{item:{id:99,kind,node:'core',session,title,detail:'Detalle',options:['Permitir','Rechazar']}}});
    const row = elements['attention-items'].children[1];
    assert.equal(row.children[0].textContent, expected);
    assert.deepEqual(row.children.slice(0,2).map(child => child.tag), ['strong','p']);
    assert.equal(row.children[1].textContent, 'Detalle');
    handlers['attention-changed']({payload:{resolved_ids:[99]}});
  }
  assert.equal(elements['attention-items'].children[0].children[0].textContent, 'n / s');
  const longDetail = 'Motivo\nCuándo se usa\nInstrucciones\n' + 'x'.repeat(14000) + '\nÚltima línea <segura>';
  handlers['attention-changed']({payload:{item:{id:99,kind:'needs_you',session:'nova.skill.confirm:abcd',detail:longDetail,options:['Permitir','Rechazar']}}});
  const skillRow = elements['attention-items'].children.find(row => row.children[1]?.textContent === longDetail);
  assert.ok(skillRow, 'complete skill detail is assigned as textContent');
  assert.equal(skillRow.children[1].className, 'skill-confirm-detail');
  assert.deepEqual(skillRow.children.filter(child => child.tag === 'button').map(child => child.textContent), ['Permitir', 'Rechazar']);
  handlers['attention-changed']({payload:{resolved_ids:[99]}});
  handlers['attention-changed']({payload:{item:sentinelItem}});
  assert.deepEqual(elements['attention-items'].children[0].children.slice(2).map(el=>el.textContent), ['yes', '']);
  listed=[]; doc.hidden=true; docHandlers.visibilitychange(); await new Promise(resolve=>setImmediate(resolve)); assert.equal(listCalls,1);
  doc.hidden=false; docHandlers.visibilitychange(); await new Promise(resolve=>setImmediate(resolve));
  assert.equal(listCalls,2); assert.equal(elements['attention-badge'].hidden,true); assert.equal(elements['attention-badge'].textContent,'⚑ 0');
  listed=[item]; docHandlers.visibilitychange(); await new Promise(resolve=>setImmediate(resolve));
  assert.equal(elements['attention-badge'].hidden,false);
  assert.equal(elements['attention-badge'].textContent,'⚑ 1');
  elements['attention-badge'].handlers.click(); assert.equal(elements['attention-dialog'].hidden,false);
  let scrolled = 0;
  Element.prototype.scrollIntoView = function() { scrolled++; };
  mounted.open(7); await new Promise(resolve=>setImmediate(resolve));
  assert.ok(scrolled > 0, 'deep link scrolls the matching notification');
  const before = listCalls; mounted.open(); await new Promise(resolve=>setImmediate(resolve));
  assert.ok(listCalls > before, 'opening refreshes the notification list');
  elements['attention-close'].handlers.click(); assert.equal(elements['attention-dialog'].hidden,true);
  elements['attention-badge'].handlers.click();
  let row=elements['attention-items'].children[0];
  row.children[2].handlers.click(); await new Promise(resolve=>setImmediate(resolve));
  assert.equal(elements['attention-status'].textContent,''); assert.match(elements['attention-items'].children[0].children.at(-1).textContent,/refused/); assert.equal(mounted.state().count,1);
  fails=false; row=elements['attention-items'].children[0]; row.children[2].handlers.click(); await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(sent,[[7,'yes'],[7,'yes']]); assert.equal(mounted.state().count,0);
  handlers['attention-changed']({payload:{item:{id:8,kind:'needs_you',node:'n',session:'s',detail:'free'}}});
  row=elements['attention-items'].children[0]; let freeForm=row.children[2]; let freeInput=freeForm.querySelector('input');
  freeInput.value='answer'; freeInput.focus(); freeInput.setSelectionRange(1,4,'forward');
  handlers['attention-changed']({payload:{item:{id:9,kind:'needs_you',node:'n',session:'other',options:['yes']}}});
  assert.equal(elements['attention-badge'].hidden,false); assert.equal(elements['attention-badge'].textContent,'⚑ 2');
  freeForm=elements['attention-items'].children[0].children[2]; freeInput=freeForm.querySelector('input');
  assert.equal(freeInput.value,'answer'); assert.equal(doc.activeElement,freeInput,'focus survives another notification'); assert.deepEqual([freeInput.selectionStart,freeInput.selectionEnd,freeInput.selectionDirection],[1,4,'forward']);
  fails=true; freeForm.handlers.submit({preventDefault(){}}); await new Promise(resolve=>setImmediate(resolve));
  freeForm=elements['attention-items'].children[0].children[2]; freeInput=freeForm.querySelector('input');
  assert.equal(freeInput.value,'answer'); assert.equal(doc.activeElement,freeInput,'focus survives refusal'); assert.deepEqual([freeInput.selectionStart,freeInput.selectionEnd,freeInput.selectionDirection],[1,4,'forward']); assert.equal(elements['attention-status'].textContent,''); assert.match(elements['attention-items'].children[0].children.at(-1).textContent,/refused/); assert.ok(!elements['attention-items'].children[1].children.some(child=>/refused/.test(child.textContent)));
  fails=false; freeForm.handlers.submit({preventDefault(){}}); await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(sent.at(-1),[8,'answer']);
  handlers['attention-changed']({payload:{resolved_ids:[9]}});
  handlers['attention-changed']({payload:{item}});
  handlers['attention-changed']({payload:{resolved_ids:[7]}});
  assert.equal(elements['attention-badge'].hidden,true); assert.equal(elements['attention-dialog'].hidden,false);
  let runOpened=null;
  const scheduleView=await require('../dist/attention.js').mount(doc, {list:async()=>({items:[{id:15,kind:'finished',node:'nova',session:'nova.schedule:run-123'}]})}, async()=>{}, {onSchedule:id=>{runOpened=id;}});
  scheduleView.open(); await new Promise(resolve=>setImmediate(resolve));
  row=elements['attention-items'].children[0];
  row.children.find(child=>child.textContent==='Ver ejecución').handlers.click();
  assert.equal(runOpened,'run-123'); assert.equal(scheduleView.state().open,false);
  const frames = [], resize = new Set();
  global.window = {requestAnimationFrame: cb => frames.push(cb), addEventListener:(type, cb) => { if (type === 'resize') resize.add(cb); }, removeEventListener:(type, cb) => { if (type === 'resize') resize.delete(cb); }};
  const flush = () => { while (frames.length) frames.shift()(); };
  const skill = {id: 42, kind:'needs_you', session:'nova.skill.confirm:123', detail:'Texto', options:['Permitir','Rechazar']};
  Element.prototype.scrollHeight = 100; Element.prototype.clientHeight = 100; Element.prototype.scrollTop = 0;
  const skillEvents = {};
  const skillView = await require('../dist/attention.js').mount(doc, {list:async()=>({items:[skill]}), answer:async()=>{}}, async(type,cb)=>{skillEvents[type]=cb;});
  await skillView.open(); flush();
  let skillCard = elements['attention-items'].children[0], detail = skillCard.children[1], hint = skillCard.children[2];
  assert.equal(hint.hidden, true, 'no hint when detail fits');
  detail.scrollHeight = 300; detail.clientHeight = 100;
  for (const cb of resize) cb(); flush();
  assert.equal(hint.hidden, false);
  assert.equal(hint.textContent, 'Sigue más abajo: desliza para leerlo entero');
  assert.deepEqual(skillCard.children.slice(3).map(button => [button.textContent, button.disabled]), [['Permitir',false],['Rechazar',false]]);
  detail.scrollTop = 100; detail.handlers.scroll();
  skillEvents['attention-changed']({payload:{item:{...skill}}});
  skillCard = elements['attention-items'].children[0]; detail = skillCard.children[1]; hint = skillCard.children[2];
  detail.scrollHeight = 300; detail.clientHeight = 100; flush();
  assert.equal(detail.scrollTop, 100);
  assert.equal(hint.textContent, 'Sigue más abajo: desliza para leerlo entero');
  detail.scrollTop = 192; detail.handlers.scroll();
  assert.equal(hint.textContent, 'Has leído el texto completo');
  detail.scrollTop = 40; detail.handlers.scroll();
  assert.equal(hint.textContent, 'Has leído el texto completo');
  const oldDetail = detail;
  skillEvents['attention-changed']({payload:{item:{...skill}}});
  skillCard = elements['attention-items'].children[0]; detail = skillCard.children[1]; hint = skillCard.children[2];
  detail.scrollHeight = 300; detail.clientHeight = 100; flush();
  assert.equal(detail.scrollTop, 40, 'scroll position survives render');
  assert.equal(hint.textContent, 'Has leído el texto completo');
  assert.equal(resize.size, 1, 'discarded resize listeners removed');
  assert.equal(oldDetail.handlers.scroll, undefined, 'discarded scroll listener removed');
  skillEvents['attention-changed']({payload:{resolved_ids:[42]}}); flush();
  assert.equal(resize.size, 0);
  delete global.window;
  assert.match(attentionCss, /max-height\s*:\s*min\(55vh,\s*520px\)/);
  assert.match(attentionCss, /\.skill-confirm-detail\s*\{(?=[^}]*border\s*:\s*2px solid var\(--ink\))(?=[^}]*padding\s*:\s*8px)(?=[^}]*scrollbar-width\s*:\s*thin)(?=[^}]*scrollbar-color\s*:\s*var\(--ink\)\s+var\(--paper\))[^}]*\}/);
  assert.match(attentionCss, /\.skill-confirm-detail::-webkit-scrollbar-thumb/);
  console.log('attention modal state and view passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
