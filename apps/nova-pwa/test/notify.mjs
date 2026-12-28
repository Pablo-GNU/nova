import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

function setup({permission='default', installed=true, push=true, existing=null, fail=false, storage={}} = {}) {
  const calls=[], listeners={}, swListeners={}, elements=[];
  class Element { constructor(tag) { this.tag=tag; this.children=[]; this.listeners={}; this.hidden=false; elements.push(this); } append(...nodes){this.children.push(...nodes);} appendChild(n){this.append(n);} setAttribute(k,v){this[k]=v;} addEventListener(k,f){this.listeners[k]=f;} click(){this.listeners.click?.();} remove(){this.removed=true;} }
  const panel=new Element('panel'); const document={body:new Element('body'), visibilityState:'visible', createElement:t=>new Element(t), getElementById:id=>id==='settings-panel-general'?panel:null, addEventListener(){}};
  let sub=existing; const makeSub=key=>({options:{applicationServerKey:new Uint8Array(key).buffer}, toJSON:()=>({endpoint:'subscription'}), unsubscribe:async()=>{calls.push('unsubscribe'); sub=null; return true;}});
  const registration={pushManager:{getSubscription:async()=>sub, subscribe:async o=>{calls.push('subscribe'); sub=makeSub(o.applicationServerKey); return sub;}}};
  const navigator={standalone:installed, serviceWorker:{register:async()=>{calls.push('register'); return registration;}, ready:Promise.resolve(registration), addEventListener:(n,f)=>swListeners[n]=f}, clearAppBadge:async()=>{}};
  const Notification={permission, requestPermission(){calls.push('permission'); return Promise.resolve(Notification.permission);}};
  const window={navigator, Notification, PushManager:function(){}, matchMedia:()=>({matches:false}), __TAURI__:{event:{listen:async(n,f)=>{listeners[n]=f;}},core:{invoke:async (cmd)=>{calls.push(cmd); if(cmd==='push_key') return 'AQID'; if(cmd==='push_subscribe' && fail) throw Error();}}}, addEventListener:(n,f)=>listeners[n]=f, dispatchEvent(){}};
  if (!push) delete window.PushManager;
  const localStorage={getItem:k=>storage[k]||null,setItem:(k,v)=>storage[k]=v,removeItem:k=>delete storage[k]};
  vm.runInNewContext(readFileSync(new URL('../notify.js', import.meta.url),'utf8'), {window, navigator, document, Notification, localStorage, Uint8Array, atob:s=>Buffer.from(s,'base64').toString('binary'), CustomEvent:class{}});
  const flush=async()=>{for(let i=0;i<20;i++) await Promise.resolve();};
  const button=text=>elements.find(e=>e.tag==='button' && e.textContent===text && !e.removed);
  return {calls,listeners,swListeners,elements,button,flush,Notification,makeSub,storage,window};
}
test('resubscription renders enabled label and status', async()=>{const s=setup({permission:'granted'}); await s.flush(); s.swListeners.message({data:{type:'nova-resubscribe'}}); await s.flush(); assert.ok(s.button('Desactivar')); assert.ok(s.elements.some(e=>e.textContent==='Activados'));});
test('notification opens deep link without clicking the badge', async()=>{
  const s=setup(); const urls=[]; s.window.novaPwa={openUrl:url=>urls.push(url)};
  s.swListeners.message({data:{type:'nova-open',url:'nova://notifications'}});
  assert.deepEqual(urls,['nova://notifications']);
});
test('asks synchronously and enables in order', async()=>{const s=setup({permission:'granted'}); await s.flush(); s.button('Activar').click(); assert.equal(s.calls.at(-1),'permission'); await s.flush(); assert.deepEqual(s.calls.slice(-4),['permission','push_key','subscribe','push_subscribe']);});
test('default permission does not subscribe', async()=>{const s=setup(); await s.flush(); s.button('Activar').click(); await s.flush(); assert.ok(!s.calls.includes('subscribe'));});
test('unavailable or blocked notifications hide the button and show guidance', async()=>{
  for (const [options, message] of [[{installed:false}, 'Para recibir avisos, añade Nova a la pantalla de inicio.'], [{push:false}, 'Para recibir avisos, añade Nova a la pantalla de inicio.'], [{permission:'denied'}, 'Bloqueados: actívalos en Ajustes del iPhone, en Notificaciones, Nova.']]) {
    const s=setup(options); await s.flush(); assert.equal(s.button('Activar').hidden,true); assert.ok(s.elements.some(e=>e.textContent===message));
  }
});
test('other key is unsubscribed before subscribe',async()=>{const old={options:{applicationServerKey:new Uint8Array([9]).buffer},unsubscribe:async()=>{s.calls.push('old unsubscribe');},toJSON:()=>({})}; const s=setup({permission:'granted',existing:old}); await s.flush(); s.swListeners.message({data:{type:'nova-resubscribe'}}); await s.flush(); assert.ok(s.calls.includes('old unsubscribe')); assert.ok(s.calls.indexOf('old unsubscribe')<s.calls.indexOf('subscribe'));});
test('failed core subscribe removes phone subscription',async()=>{const s=setup({permission:'granted',fail:true}); await s.flush(); s.button('Activar').click(); await s.flush(); assert.equal(s.calls.at(-1),'unsubscribe');});
test('off removes core before phone',async()=>{let s; const old={options:{applicationServerKey:new Uint8Array([1,2,3]).buffer},toJSON:()=>({}),unsubscribe:async()=>s.calls.push('unsubscribe')}; s=setup({permission:'granted',existing:old}); await s.flush(); s.button('Desactivar').click(); await s.flush(); assert.deepEqual(s.calls.slice(-2),['push_unsubscribe','unsubscribe']);});
test('ready resends existing subscription',async()=>{const old={toJSON:()=>({}),options:{applicationServerKey:new Uint8Array([1,2,3]).buffer}}; const s=setup({permission:'granted',existing:old}); await s.flush(); s.listeners['nova-pwa-ready'](); await s.flush(); assert.ok(s.calls.includes('push_subscribe'));});
test('ready remembers a successfully resent existing subscription',async()=>{const old={toJSON:()=>({})}; const storage={}; const s=setup({permission:'granted',existing:old,storage}); await s.flush(); await s.listeners['nova-pwa-ready'](); assert.equal(storage['nova-notify-enabled'],'1');});
test('failed resend retains the phone subscription and retries on ready',async()=>{const old={toJSON:()=>({})}; const s=setup({permission:'granted',existing:old,fail:true}); await s.flush(); await s.listeners['nova-pwa-ready'](); assert.ok(s.button('Desactivar')); await s.listeners['nova-pwa-ready'](); assert.equal(s.calls.filter(x=>x==='push_subscribe').length,2);});
test('silent restoration requires granted permission',async()=>{for(const permission of ['default','denied']) {const s=setup({permission,storage:{'nova-notify-enabled':'1'}}); await s.flush(); await s.listeners['nova-pwa-ready'](); assert.ok(!s.calls.includes('subscribe'));}});
test('not installed shows guidance',async()=>{const s=setup({installed:false}); await s.flush(); assert.ok(s.elements.some(e=>e.textContent==='Para recibir avisos, añade Nova a la pantalla de inicio.'));});
test('card dismissal is remembered',async()=>{const storage={}; const s=setup({storage}); await s.flush(); s.listeners['nova-pwa-ready'](); await s.flush(); assert.ok(s.elements.some(e=>e.textContent==='¿Quieres que Nova te avise en el iPhone?')); s.button('Ahora no').click(); const next=setup({storage}); await next.flush(); next.listeners['nova-pwa-ready'](); await next.flush(); assert.ok(!next.button('Ahora no'));});
test('double touch starts only one operation',async()=>{const s=setup({permission:'granted'}); await s.flush(); const b=s.button('Activar'); b.click(); b.click(); await s.flush(); assert.equal(s.calls.filter(x=>x==='permission').length,1);});
test('lost enabled subscription is restored once on ready without asking',async()=>{const storage={}; const first=setup({permission:'granted',storage}); await first.flush(); first.button('Activar').click(); await first.flush(); assert.equal(storage['nova-notify-enabled'],'1'); const next=setup({permission:'granted',storage}); await next.flush(); await next.listeners['nova-pwa-ready'](); await next.flush(); assert.deepEqual(next.calls.slice(-3),['push_key','subscribe','push_subscribe']); assert.ok(!next.calls.includes('permission')); await next.listeners['nova-pwa-ready'](); assert.equal(next.calls.filter(x=>x==='subscribe').length,1); assert.ok(next.button('Desactivar')); assert.ok(next.elements.some(e=>e.textContent==='Activados'));});
test('disabled preference is forgotten and never silently restored',async()=>{const storage={}; const s=setup({permission:'granted',storage}); await s.flush(); s.button('Activar').click(); await s.flush(); s.button('Desactivar').click(); await s.flush(); assert.equal(storage['nova-notify-enabled'],undefined); const next=setup({permission:'granted',storage}); await next.flush(); await next.listeners['nova-pwa-ready'](); await next.flush(); assert.ok(!next.calls.includes('subscribe'));});
test('failed silent restoration reports the existing error state',async()=>{const s=setup({permission:'granted',fail:true,storage:{'nova-notify-enabled':'1'}}); await s.flush(); await s.listeners['nova-pwa-ready'](); await s.flush(); assert.ok(s.calls.includes('unsubscribe')); assert.ok(!s.calls.includes('permission')); assert.ok(s.elements.some(e=>e.textContent==='No se pudieron activar. Inténtalo de nuevo.'));});
