const assert = require('node:assert/strict');
const {create} = require('../dist/attention.js');
(async () => {
  const item = {id: 7, node: 'n', session: 's', detail: 'Question?', options: ['yes', 'no']};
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
  const makeForm=()=>{ const form=new Element(), input=new Element(), button=new Element(); form.querySelector=selector=>selector==='input'?input:button; return form; };
  elements['attention-free-text']={content:{firstElementChild:{cloneNode:makeForm}}};
  const doc={getElementById:id=>elements[id],createElement:()=>new Element(),addEventListener(){}};
  const handlers={}, sent=[]; let fails=true;
  const mounted=await require('../dist/attention.js').mount(doc, {list: async()=>({items:[item]}), answer: async(id,value)=>{sent.push([id,value]);if(fails)throw Error('refused');}}, async(type,cb)=>{handlers[type]=cb;});
  assert.equal(elements['attention-badge'].textContent,'⚑ 1');
  elements['attention-badge'].handlers.click(); assert.equal(elements['attention-dialog'].hidden,false);
  elements['attention-close'].handlers.click(); assert.equal(elements['attention-dialog'].hidden,true);
  elements['attention-badge'].handlers.click();
  let row=elements['attention-items'].children[0];
  row.children[2].handlers.click(); await new Promise(resolve=>setImmediate(resolve));
  assert.match(elements['attention-status'].textContent,/refused/); assert.equal(mounted.state().count,1);
  fails=false; row=elements['attention-items'].children[0]; row.children[2].handlers.click(); await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(sent,[[7,'yes'],[7,'yes']]); assert.equal(mounted.state().count,0);
  handlers['attention-changed']({payload:{item:{id:8,node:'n',session:'s',detail:'free'}}});
  row=elements['attention-items'].children[0]; const freeForm=row.children[2]; freeForm.querySelector('input').value='answer';
  freeForm.handlers.submit({preventDefault(){}}); await new Promise(resolve=>setImmediate(resolve));
  assert.deepEqual(sent.at(-1),[8,'answer']);
  handlers['attention-changed']({payload:{item}});
  handlers['attention-changed']({payload:{resolved_ids:[7]}});
  assert.equal(elements['attention-badge'].hidden,true); assert.equal(elements['attention-dialog'].hidden,false);
  console.log('attention modal state and view passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
