const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const dist = path.join(__dirname, '../dist');
const read = name => fs.readFileSync(path.join(dist, name), 'utf8');
const tick = () => new Promise(setImmediate);
const deferred = () => { let resolve, reject; const promise = new Promise((a,b) => {resolve=a; reject=b;}); return {promise,resolve,reject}; };
const madrid = {setting:'auto',effective:'Europe/Madrid',source:'default'};
const mexico = {setting:'auto',effective:'America/Mexico_City',source:'location'};
class Element {
  constructor(tag, doc) { Object.assign(this,{tagName:tag,doc,handlers:{},children:[],attrs:{},dataset:{},hidden:false,disabled:false,checked:false,value:'',_text:''}); }
  get textContent() { return this._text + this.children.map(n=>n.textContent).join(''); }
  set textContent(value) { this._text=String(value); this.children=[]; }
  append(...nodes) { this.children.push(...nodes); }
  appendChild(node) { this.children.push(node); return node; }
  replaceChildren(...nodes) { this.children=nodes; this._text=''; this.redraws=(this.redraws || 0)+1; }
  setAttribute(name,value) { this.attrs[name]=String(value); }
  getAttribute(name) { return this.attrs[name] ?? null; }
  addEventListener(name,fn) { (this.handlers[name] ||= []).push(fn); }
  insertAdjacentElement(_,node) { this.doc.nodes[node.id]=node; }
  focus() { this.doc.activeElement=this; }
  contains(node) { return this===node || this.children.some(child=>child.contains(node)); }
  fire(name,extra={}) { return (this.handlers[name] || []).map(fn=>fn({target:this,preventDefault(){},stopPropagation(){},...extra})).at(-1); }
}
function documentFor(ids) {
  const doc={nodes:{},activeElement:null,createElement(tag){return new Element(tag,this);},createElementNS(_,tag){return this.createElement(tag);},getElementById(id){return this.nodes[id];},addEventListener(){}};
  for(const id of ids) doc.nodes[id]=doc.createElement('div');
  return doc;
}
const settingsIds=['open','dialog','close','widget','voice','autostart','status','input','output','refresh-devices','brain-model','brain-level','brain-apply','brain-status','persona-gentleman','persona-neutral','persona-error','location','location-save','location-error','time-zone','time-zone-status','time-zone-error'].map(id=>'settings-'+id);
async function settingsEnv(initial=madrid) {
  const doc=documentFor(settingsIds), nodes=doc.nodes, handlers={}, calls=[];
  nodes['settings-dialog'].hidden=true; nodes['settings-time-zone'].disabled=true;
  let get = () => Promise.resolve(initial), set = () => Promise.resolve(initial);
  const invoke=(name,args)=>{
    calls.push([name,args]);
    if(name==='time_zone_get') return get();
    if(name==='time_zone_set') return set(args);
    if(name==='settings_get') return Promise.resolve({widget:false,autostart:{state:'disabled'}});
    if(name==='persona_get') return Promise.resolve('gentleman');
    if(name==='location_get') return Promise.resolve('');
    if(name==='voice_devices') return Promise.resolve({inputs:[],outputs:[],missing_notice:''});
    return Promise.reject('unsupported');
  };
  const window={__TAURI__:{core:{invoke},event:{listen:async(name,fn)=>{handlers[name]=fn;}}},ComicDropdown:{create(node){node.trigger=node;node.close=()=>{};return node;}}};
  const context={window,document:doc,Intl,Promise,console};
  // Startup deliberately fails; each test controls the settings load independently.
  get=()=>Promise.reject('offline');
  vm.runInNewContext(read('time-zone.js'),context); await tick();
  get=()=>Promise.resolve(initial);
  vm.runInNewContext(read('settings.js'),context);
  const view=window.Settings.create({invoke});
  return {doc,nodes,window,handlers,calls,view,setGet(fn){get=fn;},setSave(fn){set=fn;},event(value){handlers['time-zone-changed']({payload:value});},async open(){await view.open();await tick();},close(){nodes['settings-close'].fire('click');}};
}
const all=node=>[node,...node.children.flatMap(all)], find=(node,p)=>all(node).find(p);

test('native select layout and accessibility match settings controls',()=>{
  const html=read('index.html'), css=read('app.css');
  assert.match(html, /<legend>Zona horaria<\/legend><div class="settings-row"><span>Zona<\/span><select id="settings-time-zone" aria-label="Zona horaria"/);
  assert.match(html, /<div class="settings-row"><span>Modelo<\/span>/);
  assert.doesNotMatch(css, /settings-time-zone-label/);
  assert.match(css, /#settings-time-zone\s*\{[^}]*border:\s*3px solid var\(--ink\)[^}]*background:\s*var\(--paper\)[^}]*font:[^;]*[89]00[^;]*[^}]*box-shadow:/);
  assert.match(css, /#settings-time-zone\s*\{[^}]*height:\s*44px/);
  assert.match(css, /#settings-time-zone\s*\{[^}]*width:\s*100%/);
});

test('load, options, four explanations, save and disabled state',async()=>{
  const e=await settingsEnv(); await e.open(); const select=e.nodes['settings-time-zone'], status=e.nodes['settings-time-zone-status'];
  assert.equal(select.value,'auto'); assert.equal(select.disabled,false); assert.equal(select.children[0].textContent,'Automática');
  assert(all(select).some(n=>n.value==='America/Mexico_City' && n.textContent==='America/Mexico City'));
  for(const [value,text] of [[mexico,'Ahora: America/Mexico City, por tu ubicación'],[{...madrid,source:'server'},'Ahora: Europe/Madrid, por el servidor'],[{setting:'Europe/Madrid',effective:'Europe/Madrid',source:'manual'},'Ahora: Europe/Madrid, elegida por ti'],[madrid,'Ahora: Europe/Madrid, por defecto']]) {e.event(value);assert.equal(status.textContent,text);}
  const pending=deferred(); e.setSave(()=>pending.promise); select.value='America/Mexico_City'; const saving=select.fire('change');
  assert.equal(select.disabled,true); assert.equal(e.calls.at(-1)[0],'time_zone_set'); assert.equal(e.calls.at(-1)[1].setting,'America/Mexico_City');
  pending.resolve({setting:'America/Mexico_City',effective:'America/Mexico_City',source:'manual'}); await saving;
  assert.equal(select.disabled,false); assert.equal(select.value,'America/Mexico_City'); assert.equal(status.textContent,'Ahora: America/Mexico City, elegida por ti');
});

test('error rolls back, and newer event wins over success or failure',async()=>{
  const e=await settingsEnv(); await e.open(); const select=e.nodes['settings-time-zone'], error=e.nodes['settings-time-zone-error'];
  let pending=deferred(); e.setSave(()=>pending.promise); select.value='America/Mexico_City'; let saving=select.fire('change'); pending.reject('offline'); await saving;
  assert.equal(select.value,'auto'); assert.equal(select.disabled,false); assert.equal(error.textContent,'No se pudo guardar la zona horaria. Inténtalo de nuevo.');
  pending=deferred(); select.value='America/Mexico_City'; saving=select.fire('change'); const remote={setting:'Europe/Madrid',effective:'Europe/Madrid',source:'manual'}; e.event(remote); assert.equal(select.disabled,true); pending.resolve({setting:'America/Mexico_City',effective:'America/Mexico_City',source:'manual'}); await saving;
  assert.equal(select.value,'Europe/Madrid'); assert.equal(e.window.TimeZone.get(),'Europe/Madrid'); assert.equal(select.disabled,false);
  pending=deferred(); select.value='America/Mexico_City'; saving=select.fire('change'); e.event(mexico); pending.reject('offline'); await saving;
  assert.equal(select.value,'auto'); assert.equal(e.window.TimeZone.get(),'America/Mexico_City'); assert.equal(error.textContent,'No se pudo guardar la zona horaria. Inténtalo de nuevo.'); assert.equal(select.disabled,false);
});

test('unrecognized save response restores newest known selection',async()=>{
  const e=await settingsEnv(); await e.open(); const select=e.nodes['settings-time-zone'], error=e.nodes['settings-time-zone-error'];
  e.setSave(()=>Promise.resolve({setting:'Future/Zone',effective:'Future/Zone',source:'manual'}));
  select.value='America/Mexico_City'; await select.fire('change');
  assert.equal(select.value,'auto'); assert.equal(select.disabled,false); assert.equal(e.window.TimeZone.get(),'Europe/Madrid');
  assert.equal(error.textContent,'Este dispositivo no reconoce esa zona horaria.');
});

test('unsupported core differs from offline and retries after reopening',async()=>{
  const e=await settingsEnv(); let count=0; e.setGet(()=>{count++;return Promise.reject('unknown command time_zone_get');}); await e.open();
  assert.equal(e.nodes['settings-time-zone-status'].textContent,'Actualiza Nova para elegir la zona horaria'); assert.equal(e.nodes['settings-time-zone'].disabled,true); assert.equal(e.window.TimeZone.get(),'Europe/Madrid');
  e.close(); e.setGet(()=>{count++;return Promise.reject('core error "unsupported": time zone requires protocol minor 22');}); await e.open(); assert.equal(e.nodes['settings-time-zone-status'].textContent,'Actualiza Nova para elegir la zona horaria'); assert.equal(e.nodes['settings-time-zone'].disabled,true);
  e.close(); e.setGet(()=>{count++;return Promise.reject('offline');}); await e.open(); assert.equal(e.nodes['settings-time-zone-status'].textContent,'No se pudo leer la zona horaria.'); assert.equal(e.nodes['settings-time-zone'].disabled,true);
  e.close(); e.setGet(()=>{count++;return Promise.resolve(mexico);}); await e.open(); assert.equal(count,4); assert.equal(e.nodes['settings-time-zone-status'].textContent,'Ahora: America/Mexico City, por tu ubicación'); assert.equal(e.nodes['settings-time-zone'].disabled,false);
});

test('startup get cannot overwrite a newer settings result',async()=>{
  const startup=deferred(), handlers={}; let calls=0;
  const invoke=()=>{calls++;return startup.promise;};
  const window={__TAURI__:{core:{invoke},event:{listen:async(name,fn)=>{handlers[name]=fn;}}}};
  vm.runInNewContext(read('time-zone.js'),{window,Intl,Promise}); await tick(); assert.equal(calls,1);
  window.TimeZone.update(mexico); startup.resolve(madrid); await tick(); assert.equal(window.TimeZone.get(),'America/Mexico_City');
});

test('task list redraws in new zone but waits for an open editor',async()=>{
  const zone=require('../dist/time-zone.js'), time=require('../dist/schedule-time.js'), {mount}=require('../dist/schedules.js');
  zone.update(madrid); global.window={TimeZone:zone};
  try {
    const doc=documentFor(['schedules-open','schedules-dialog','schedules-close','schedules-back','schedules-title','schedules-status','schedules-items']);
    const task={id:'a',name:'A',instruction:'Original',cron:'30 7 * * *',enabled:true,next_run_at:{unix:Date.parse('2025-01-08T13:30:00Z')/1000},deliver:{conversation:true}};
    await mount(doc,{list:async()=>({ok:true,tasks:[task],control_id:'pc'})},async()=>{}, {confirm:()=>true});
    doc.nodes['schedules-open'].fire('click'); await tick(); const items=doc.nodes['schedules-items'];
    assert.match(items.textContent,/14:30/); const oldCard=items.children[1]; zone.update(mexico); assert.notEqual(items.children[1],oldCard); assert.match(items.textContent,/07:30/); assert.match(time.nextText(task.next_run_at.unix,Date.parse('2025-01-08T12:00:00Z')),/07:30/);
    find(items,n=>n.getAttribute('aria-label')==='Cambiar qué hace').fire('click'); const editor=find(items,n=>n.className==='task-editor'), input=find(editor,n=>n.getAttribute('aria-label')==='Qué tiene que hacer'); input.value='Borrador'; input.fire('input'); const before=items.children[1], redraws=items.redraws;
    zone.update(madrid); assert.equal(items.redraws,redraws); assert.equal(items.children[1],before); assert.equal(find(items,n=>n.className==='task-editor'),editor); assert.equal(input.value,'Borrador');
    find(editor,n=>n.textContent==='Cancelar').fire('click'); assert.match(items.textContent,/14:30/); assert.equal(find(items,n=>n.className==='task-editor'),undefined);
  } finally {delete global.window; zone.update(madrid);}
});
