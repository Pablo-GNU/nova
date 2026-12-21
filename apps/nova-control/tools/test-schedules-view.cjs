const assert = require('node:assert/strict');
const {mount} = require('../dist/schedules.js');
class Element {
  constructor(tag='div') { this.tagName=tag; this.children=[]; this.handlers={}; this.hidden=false; this.textContent=''; this.checked=false; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children=nodes; }
  addEventListener(name,fn) { this.handlers[name]=fn; }
  setAttribute(name,value) { this[name]=value; }
}
const tick=()=>new Promise(setImmediate);
const descendants = e => [e,...e.children.flatMap(descendants)];
const text = e => descendants(e).map(n=>n.textContent).join(' ');
const find = (e, predicate) => descendants(e).find(predicate);
(async()=>{
  const ids=['schedules-open','schedules-dialog','schedules-close','schedules-back','schedules-title','schedules-status','schedules-items','schedule-form','schedule-name','schedule-instruction','schedule-preset','schedule-time','schedule-day','schedule-cron','schedule-time-row','schedule-day-row','schedule-cron-row','schedule-ntfy','schedule-conversation','schedule-voice','schedule-device','schedule-save','schedule-delete'];
  const elements=Object.fromEntries(ids.map(id=>[id,new Element()]));
  const doc={getElementById:id=>elements[id],createElement:tag=>new Element(tag)};
  const handlers={}, calls=[];
  const task={id:'t1',name:'Noticias',describe_es:'Cada día',next_run_at:{madrid:'mañana 07:00'},last_run:{status:'ok',delayed:true},enabled:true};
  const run={id:'r1',status:'error',delayed:true,started_at:1700000000,output:'Resultado',error:'Hubo un problema'};
  const transport={list:async()=>({ok:true,tasks:[task]}), enable:async(...a)=>{calls.push(['enable',...a]);return {ok:true};},runNow:async(...a)=>{calls.push(['runNow',...a]);return {ok:true};},runs:async(...a)=>{calls.push(['runs',...a]);return {ok:true,runs:[run]};}};
  const view=await mount(doc,transport,async(name,cb)=>{handlers[name]=cb;});
  elements['schedules-open'].handlers.click(); await tick();
  const items=elements['schedules-items'];
  assert.equal(elements['schedules-dialog'].hidden,false);
  for(const s of ['Noticias','Cada día','mañana 07:00','con retraso']) assert.match(text(items),new RegExp(s));
  const toggle=find(items,e=>e.role==='switch'); assert.equal(toggle['aria-checked'],'true'); toggle.handlers.click(); await tick();
  find(items,e=>e.textContent==='Ejecutar ahora').handlers.click(); await tick();
  find(items,e=>e.textContent==='Noticias').handlers.click(); await tick();
  assert.deepEqual(calls,[['enable','t1',false],['runNow','t1'],['runs','t1',20]]);
  assert.match(text(items),/error/i); assert.match(text(items),/con retraso/); assert.match(text(items),/Hubo un problema/); assert.match(text(items),/Resultado/);
  assert(find(items,e=>e.tagName==='details'), 'output is expandable');
  elements['schedules-back'].handlers.click();
  handlers['schedule-changed']({payload:[{...task,name:'Actualizada'}]});
  assert.match(text(items),/Actualizada/);
  elements['schedules-close'].handlers.click(); assert.equal(elements['schedules-dialog'].hidden,true);
  transport.enable=async()=>({ok:false,error:{message:'No autorizado'}});
  elements['schedules-open'].handlers.click(); await tick();
  const failed=find(items,e=>e.role==='switch'); failed.handlers.click(); await tick();
  assert.match(elements['schedules-status'].textContent,/No autorizado/); assert.equal(failed['aria-checked'],'true');
  await view.openRun('r1');
  assert.equal(elements['schedules-dialog'].hidden,false);
  assert.equal(elements['schedules-title'].textContent,'Noticias');
  assert.match(text(items),/Resultado/);
  assert.equal(find(items,e=>e.tagName==='details').open,true);
  assert.deepEqual(calls.at(-1),['runs','t1',100]);
  await view.openRun('desconocida');
  assert.match(elements['schedules-status'].textContent,/No se encontró/);
  transport.list=async()=>({ok:true,tasks:[task,{...task,id:'t2',name:'Otra'}]});
  transport.runs=async id=>id==='t1' ? {ok:true,runs:[]} : {ok:true,runs:[run]};
  await view.openRun('r1'); assert.equal(elements['schedules-title'].textContent,'Otra');
  transport.runs=async id=>id==='t1' ? {ok:false,error:{message:'Error'}} : {ok:true,runs:[]};
  await view.openRun('r1'); assert.match(elements['schedules-status'].textContent,/No se pudo buscar/);
  let release;
  transport.runs=()=>new Promise(resolve=>{release=resolve;});
  const pending=view.openRun('r1'); await tick();
  elements['schedules-close'].handlers.click(); release({ok:true,runs:[run]}); await pending;
  assert.equal(elements['schedules-dialog'].hidden,true);
  const settingsTabs=[];
  global.window={settingsView:{openTab:async tab=>settingsTabs.push(tab)}};
  transport.runs=async()=>({ok:true,runs:[run]});
  await require('../dist/deep-link.js').route(['nova://schedules/r1'], {schedules:Promise.resolve(view)});
  assert.deepEqual(settingsTabs,['schedules']);
  assert.equal(elements['schedules-title'].textContent,'Noticias');
  assert.equal(find(items,e=>e.tagName==='details').open,true);
  delete global.window;
  console.log('schedule list, detail, actions and errors passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
