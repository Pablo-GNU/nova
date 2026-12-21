const assert = require('node:assert/strict');
const {create} = require('../dist/attention.js');
const fs = require('node:fs');
const path = require('node:path');
const html = fs.readFileSync(path.join(__dirname, '../dist/index.html'), 'utf8');
const css = fs.readFileSync(path.join(__dirname, '../dist/app.css'), 'utf8');
assert.match(html, /<nav class="conversation-actions"[^>]*>\s*<button id="attention-badge"[^>]*hidden>/);
assert.match(html, /id="attention-dialog" class="attention-overlay mobile-sheet"/);
assert.match(css, /\.platform-mobile[^\n]*#attention-badge[^\n]*min-width:\s*44px/);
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
  let reject = true, calls = [];
  const view = create({list: async () => ({items:[item]}), answer: async (id, value) => { calls.push([id,value]); if (reject) throw Error('failed'); }});
  await view.refresh();
  assert.equal(view.state().count, 1);
  view.open(); assert.equal(view.state().open, true);
  view.close(); assert.equal(view.state().open, false); assert.deepEqual(calls, []);
  view.open(); await view.answer(7, 'yes');
  assert.equal(view.state().count, 1); assert.match(view.state().error, /failed/);
  reject = false; await view.answer(7, 'yes');
  assert.equal(view.state().count, 0); assert.match(view.state().message, /respondida/i);
  assert.deepEqual(calls, [[7,'yes'], [7,'yes']]);
  await view.refresh(); view.changed({resolved_ids:[7]});
  assert.equal(view.state().count, 0); assert.equal(view.state().open, true);
  class Element {
    constructor() { this.children=[]; this.handlers={}; this.hidden=true; this.textContent=''; this.value=''; }
    addEventListener(type, cb) { this.handlers[type]=cb; }
    setAttribute() {}
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this.children=children; }
  }
  const elements=Object.fromEntries(['attention-badge','attention-dialog','attention-close','attention-items','attention-status'].map(id=>[id,new Element()]));
  const docHandlers={};
  const doc={getElementById:id=>elements[id],createElement:()=>new Element(),addEventListener(type, cb){docHandlers[type]=cb;},activeElement:null,hidden:false,documentElement:{classList:{contains:name=>name==='platform-mobile'}}};
  const makeForm=()=>{ const form=new Element(), input=new Element(), button=new Element(); input.focus=()=>{doc.activeElement=input;}; input.setSelectionRange=(start,end,direction)=>{input.selectionStart=start;input.selectionEnd=end;input.selectionDirection=direction;}; form.querySelector=selector=>selector==='input'?input:button; return form; };
  elements['attention-free-text']={content:{firstElementChild:{cloneNode:makeForm}}};
  const handlers={}, sent=[]; let fails=true, listed=[item], listCalls=0;
  const sentinelItem = {...item, options:['Type something.', 'TYPE YOUR ANSWER', 'type something', 'Escribe tu respuesta', 'yes']};
  const mounted=await require('../dist/attention.js').mount(doc, {list: async()=>{listCalls++;return {items:listed};}, answer: async(id,value)=>{sent.push([id,value]);if(fails)throw Error('refused');}}, async(type,cb)=>{handlers[type]=cb;});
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
  assert.match(elements['attention-status'].textContent,/refused/); assert.equal(mounted.state().count,1);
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
  assert.equal(freeInput.value,'answer'); assert.equal(doc.activeElement,freeInput,'focus survives refusal'); assert.deepEqual([freeInput.selectionStart,freeInput.selectionEnd,freeInput.selectionDirection],[1,4,'forward']); assert.match(elements['attention-status'].textContent,/refused/);
  fails=false; freeForm.handlers.submit({preventDefault(){}}); await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(sent.at(-1),[8,'answer']);
  handlers['attention-changed']({payload:{resolved_ids:[9]}});
  handlers['attention-changed']({payload:{item}});
  handlers['attention-changed']({payload:{resolved_ids:[7]}});
  assert.equal(elements['attention-badge'].hidden,true); assert.equal(elements['attention-dialog'].hidden,false);
  console.log('attention modal state and view passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
