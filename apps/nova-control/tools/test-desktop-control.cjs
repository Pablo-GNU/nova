const assert = require('node:assert/strict');
const {mount} = require('../dist/desktop-control.js');
class Element {
  constructor() { this.children=[]; this.handlers={}; this.hidden=true; this.textContent=''; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children=nodes; }
  addEventListener(name, fn) { this.handlers[name]=fn; }
  setAttribute(name, value) { this[name]=value; }
}
(async () => {
  const ids=['desktop-dialog','desktop-request','desktop-time','desktop-allow','desktop-reject','desktop-banner','desktop-active','desktop-stop-all','desktop-status'];
  const elements=Object.fromEntries(ids.map(id=>[id,new Element()]));
  let resized=0, observerCallback;
  const styles={};
  elements['desktop-banner'].parentElement={style:{setProperty:(name,value)=>{styles[name]=value;}}};
  elements['desktop-banner'].offsetHeight=52;
  const defaultView={ResizeObserver:class {
    constructor(callback) { observerCallback=callback; }
    observe(node) { assert.equal(node,elements['desktop-banner']); }
  }, Event:class { constructor(type) { this.type=type; } },
  dispatchEvent(event) { assert.equal(event.type,'resize'); resized++; }};
  const doc={getElementById:id=>elements[id],createElement:()=>new Element(),
    addEventListener(){},defaultView};
  const handlers={}, calls=[];
  let tick;
  const pending={request_id:42,node:'equipo',controller:'Nova',expires_ms:121000};
  const active=[{node:'uno',controller:'Nova'},{node:'dos',controller:'gentle'}];
  const queue=[{queue_id:17,node:'equipo',controller:'agente',position:1,since_ms:123}];
  const view=await mount(doc,{snapshot:async()=>({pending:[pending],active,queue}),answer:async(...a)=>calls.push(['answer',...a]),stop:async(...a)=>calls.push(['stop',...a]),dequeue:async(...a)=>calls.push(['dequeue',...a])},async(name,cb)=>{handlers[name]=cb;},{now:()=>1000,interval:fn=>{tick=fn;}});
  const queueView=elements['desktop-banner'].children[0];
  assert.equal(queueView.children[0].textContent,'En cola');
  assert.equal(queueView.children[1].children[0].textContent,'agente espera para equipo (posición 1)');
  assert.equal(queueView.children[1].children[1].textContent,'Quitar');
  queueView.children[1].children[1].handlers.click(); await new Promise(setImmediate);
  assert.equal(elements['desktop-dialog'].hidden,false);
  assert.equal(elements['desktop-request'].textContent,'Nova quiere controlar equipo');
  assert.match(elements['desktop-time'].textContent,/2:00/);
  assert.equal(elements['desktop-banner'].hidden,false);
  observerCallback();
  assert.equal(styles['--remote-banner-height'],'52px');
  elements['desktop-banner'].offsetHeight=100;
  observerCallback();
  assert.equal(styles['--remote-banner-height'],'100px');
  assert.equal(elements['desktop-active'].children.length,2);
  assert.match(elements['desktop-active'].children[0].children[0].textContent,/uno.*Nova/);
  const label=elements['desktop-active'].children[0].children[0];
  assert.equal(label.title,label.textContent);
  assert.equal(label['aria-label'],label.textContent);
  assert.equal(elements['desktop-active'].children[0].children[1].textContent,'Parar');
  assert.equal(elements['desktop-stop-all'].hidden,false);
  elements['desktop-allow'].handlers.click(); await new Promise(setImmediate);
  elements['desktop-reject'].handlers.click(); await new Promise(setImmediate);
  const stopButton=elements['desktop-active'].children[0].children[1];
  tick();
  assert.equal(elements['desktop-active'].children[0].children[1], stopButton);
  stopButton.handlers.click(); await new Promise(setImmediate);
  elements['desktop-stop-all'].handlers.click(); await new Promise(setImmediate);
  assert.deepEqual(calls,[['dequeue',17],['answer',42,true],['answer',42,false],['stop','uno'],['stop',null]]);
  handlers['desktop-changed']({payload:{server_time_ms:100000, pending:[{...pending,expires_ms:130000}],active}});
  assert.equal(elements['desktop-time'].textContent,'Tiempo restante: 0:30');
  handlers['desktop-changed']({payload:{pending:[{...pending,remaining_ms:15000}],active}});
  assert.equal(elements['desktop-time'].textContent,'Tiempo restante: 0:15');
  handlers['desktop-changed']({payload:{pending:[],active:[active[0]]}});
  assert.equal(elements['desktop-dialog'].hidden,true); assert.equal(elements['desktop-stop-all'].hidden,true);
  handlers['desktop-changed']({payload:{pending:[],active:[],queue:[]}});
  assert.equal(queueView.children.length,0);
  assert.equal(elements['desktop-banner'].hidden,true);
  elements['desktop-banner'].offsetHeight=0;
  observerCallback();
  assert.equal(styles['--remote-banner-height'],'0px');
  assert.equal(resized,3);
  assert.ok(view);
  const retryElements=Object.fromEntries(ids.map(id=>[id,new Element()]));
  const retryHandlers={};
  await mount({getElementById:id=>retryElements[id],createElement:()=>new Element(),addEventListener(){}},
    {snapshot:async()=>{throw Error('Sin conexión');}}, async(name,cb)=>{retryHandlers[name]=cb;}, {interval:()=>{}});
  assert.match(retryElements['desktop-status'].textContent,/Sin conexión/);
  retryHandlers['desktop-changed']({payload:{pending:[],active:[]}});
  assert.equal(retryElements['desktop-status'].textContent,'');
  console.log('desktop control snapshot and actions passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
