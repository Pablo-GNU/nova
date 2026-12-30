const assert = require('node:assert/strict');
const fs = require('node:fs');
const css = fs.readFileSync(require('node:path').join(__dirname, '../dist/schedules.css'), 'utf8');
assert.match(css, /\.settings-panel\s+\.task-card\s+\.task-edit\s*\{[^}]*background:\s*var\(--paper\)/);
assert.match(css, /\.settings-panel\s+\.task-card\s+\.task-history\s*\{[^}]*box-shadow:\s*none/);
assert.match(css, /\.task-switch-track\s*\{[^}]*width:\s*52px[^}]*height:\s*40px/);
assert.match(css, /#settings-panel-schedules\s*\{[^}]*max-width:\s*none/);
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
  const doc={getElementById:id=>elements[id],createElement:tag=>new Element(tag),createElementNS:(_ns,tag)=>new Element(tag)};
  const handlers={}, calls=[];
  const task={id:'t1',name:'Noticias',cron:'0 7 * * *',instruction:'<b>Noticias</b>',deliver:{conversation:true,ntfy:true,voice_device:'propio'},next_run_at:{unix:1700000000},last_run:{status:'ok',output:'Sin novedades'},enabled:true};
  const run={id:'r1',status:'error',delayed:true,started_at:1700000000,output:'Resultado',error:'Hubo un problema'};
  const transport={list:async()=>({ok:true,tasks:[task],control_id:'propio'}), enable:async(...a)=>{calls.push(['enable',...a]);return {ok:true};},runNow:async(...a)=>{calls.push(['runNow',...a]);return {ok:true};},runs:async(...a)=>{calls.push(['runs',...a]);return {ok:true,runs:[run]};}};
  const view=await mount(doc,transport,async(name,cb)=>{handlers[name]=cb;});
  elements['schedules-open'].handlers.click(); await tick();
  const items=elements['schedules-items'];
  assert.equal(elements['schedules-dialog'].hidden,false);
  for(const s of ['Noticias','Cuándo','Qué hace','Te avisa en','Conversación','Aviso en el móvil','Este dispositivo','Sin novedades','<b>Noticias</b>']) assert(text(items).includes(s),s);
  assert.equal(descendants(items).filter(e=>e.className==='task-panel').length,3);
  assert.equal(find(items,e=>e.className==='task-instruction').title,'<b>Noticias</b>');
  handlers['schedule-changed']({payload:[{...task,enabled:false,last_run:{status:'error',error:'Fallo'}}]});
  assert(find(items,e=>e.className==='task-bubble is-error')); assert(!text(items).includes('Próxima:'));
  handlers['schedule-changed']({payload:[{...task,last_run:{status:'running'}}]});
  assert.equal(find(items,e=>e.textContent==='Ejecutando…').disabled,true);
  handlers['schedule-changed']({payload:[task]});
  const toggle=find(items,e=>e.role==='switch'); assert.equal(toggle['aria-checked'],'true'); assert(find(toggle,e=>e.className==='task-switch-track')); assert.match(text(toggle),/Activada/); toggle.handlers.click(); await tick();
  const off=find(items,e=>e.role==='switch'); assert.equal(off['aria-checked'],'false'); assert.match(text(off),/Desactivada/);
  find(items,e=>e.textContent==='Ejecutar ahora').handlers.click(); await tick();
  find(items,e=>e.textContent==='Ver historial').handlers.click(); await tick();
  assert.deepEqual(calls,[['enable','t1',false],['runNow','t1'],['runs','t1',20]]);
  assert.match(text(items),/Hubo un problema/); find(items,e=>e.textContent==='Ver resultado').handlers.click(); assert.match(text(items),/Resultado/);
  assert(find(items,e=>e.tagName==='pre'), 'output is expandable');
  find(items,e=>e.textContent==='Ver historial').handlers.click(); assert(!find(items,e=>e.className==='task-runs'));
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
  assert.equal(elements['schedules-title'].textContent,'Tareas');
  assert.match(text(items),/Resultado/);
  assert(find(items,e=>e.className==='task-run-row is-target'));
  assert.deepEqual(calls.at(-1),['runs','t1',100]);
  await view.openRun('desconocida');
  assert.match(elements['schedules-status'].textContent,/No se encontró/);
  transport.list=async()=>({ok:true,tasks:[task,{...task,id:'t2',name:'Otra'}]});
  transport.runs=async id=>id==='t1' ? {ok:true,runs:[]} : {ok:true,runs:[run]};
  await view.openRun('r1'); assert.equal(elements['schedules-title'].textContent,'Tareas');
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
  assert.equal(elements['schedules-title'].textContent,'Tareas');
  assert(find(items,e=>e.className==='task-run-row is-target'));
  delete global.window;
  console.log('schedule list, detail, actions and errors passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
