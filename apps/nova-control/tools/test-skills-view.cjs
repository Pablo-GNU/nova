const assert=require('node:assert/strict');
const skills=require('../dist/skills.js');
class Element { constructor(tag='div'){this.tagName=tag;this.children=[];this.handlers={};this.textContent='';this.attributes={};this.disabled=false;} addEventListener(n,f){this.handlers[n]=f;} append(...n){this.children.push(...n);} replaceChildren(...n){this.children=n;} setAttribute(n,v){this.attributes[n]=v;} }
const all=n=>[n,...n.children.flatMap(all)], button=(n,label)=>all(n).find(x=>x.tagName==='button'&&x.textContent===label);
(async()=>{
 let calls=[];const client=skills.client((...args)=>calls.push(args));client.list();client.get('ejemplo');client.set('ejemplo',false);client.delete('ejemplo');assert.deepEqual(calls,[['skills_get',{name:null}],['skills_get',{name:'ejemplo'}],['skill_set',{name:'ejemplo',enabled:false}],['skill_delete',{name:'ejemplo'}]]);
 const nodes={'skill-items':new Element(),'skill-status':new Element()},doc={getElementById:id=>nodes[id],createElement:tag=>new Element(tag)}; const item={name:'ejemplo',description:'Una descripción',enabled:true,updated_at:1}; let confirmation='',allow=false,resolve; const t={list:async()=>({skills:[item]}),get:async()=>({skills:[{...item,instructions:'<b>texto</b>\n  línea'}]}),set:async()=>({skills:[{...item,enabled:false}]}),delete:async()=>({skills:[]})}; const view=await skills.mount(doc,t,{confirm:m=>{confirmation=m;return allow;}}); await view.open();
 assert.ok(all(nodes['skill-items']).some(n=>n.textContent==='Activa'));let b=button(nodes['skill-items'],'Ver');assert.equal(b.attributes['aria-expanded'],'false');assert.equal(b.attributes['aria-label'],'Ver ejemplo');await b.handlers.click();assert.ok(all(nodes['skill-items']).some(n=>n.textContent==='<b>texto</b>\n  línea'));assert.equal(button(nodes['skill-items'],'Ocultar').attributes['aria-expanded'],'true');await button(nodes['skill-items'],'Ocultar').handlers.click();
 await button(nodes['skill-items'],'Borrar').handlers.click();assert.equal(confirmation,'¿Borrar «ejemplo»? Nova dejará de saber hacerlo.');allow=true;
 t.set=()=>new Promise(r=>resolve=r);const pending=button(nodes['skill-items'],'Desactivar').handlers.click();assert.ok(all(nodes['skill-items']).filter(n=>n.tagName==='button').every(n=>n.disabled));resolve({skills:[{...item,enabled:false}]});await pending;assert.ok(button(nodes['skill-items'],'Activar'));
 t.delete=async()=>{throw Error('offline');};await button(nodes['skill-items'],'Borrar').handlers.click();assert.ok(nodes['skill-status'].textContent);assert.ok(button(nodes['skill-items'],'Activar'));t.delete=async()=>({skills:[]});await button(nodes['skill-items'],'Borrar').handlers.click();assert.ok(all(nodes['skill-items']).some(n=>n.textContent==='Todavía no hay ninguna. Dile a Nova «apréndete esto» y te la propondrá.'));
 t.list=async()=>{throw 'unknown command skills_get';};await view.open();assert.equal(nodes['skill-status'].textContent,'Actualiza Nova para usar las skills');
 // A reload requested during an action waits, coalesces, and preserves its outcome.
 const make=async()=>{const n={'skill-items':new Element(),'skill-status':new Element()},d={getElementById:id=>n[id],createElement:tag=>new Element(tag)}; let lists=0; const transport={list:async()=>{lists++;return {skills:[item]};},set:async()=>({skills:[{...item,enabled:false}]}),delete:async()=>({skills:[]})}; const v=await skills.mount(d,transport,{confirm:()=>true});await v.open();return {n,transport,v,count:()=>lists};};
 {
  const x=await make();let finish,finishList;x.transport.set=()=>new Promise(r=>finish=r);x.transport.list=()=>{x.reloads=(x.reloads||0)+1;return new Promise(r=>finishList=r);};const action=button(x.n['skill-items'],'Desactivar').handlers.click();const open1=x.v.open(),open2=x.v.open();assert.equal(x.reloads,undefined);finish({skills:[{...item,enabled:false}]});await Promise.resolve();assert.ok(button(x.n['skill-items'],'Activar'));assert.equal(x.reloads,1);finishList({skills:[{...item,enabled:false}]});await Promise.all([action,open1,open2]);assert.ok(button(x.n['skill-items'],'Activar'));
 }
 {
  const x=await make();let reject;x.transport.delete=()=>new Promise((_,r)=>reject=r);x.transport.list=async()=>{x.reloads=(x.reloads||0)+1;return {skills:[item]};};const action=button(x.n['skill-items'],'Borrar').handlers.click();const opened=x.v.open();reject(Error('offline'));await Promise.all([action,opened]);assert.equal(x.reloads,1);assert.equal(x.n['skill-status'].textContent,'No se pudo borrar la skill.');assert.ok(button(x.n['skill-items'],'Desactivar'));
 }
 {
  const x=await make();let finishList;x.transport.list=()=>new Promise(r=>finishList=r);const old=x.v.open();await button(x.n['skill-items'],'Desactivar').handlers.click();finishList({skills:[item]});await old;assert.ok(button(x.n['skill-items'],'Activar'));
 }
 for (const error of ['not_found', 'No existe esa skill']) {
  const x=await make();let lists=0;x.transport.list=async()=>{lists++;return {skills:[]};};x.transport.delete=async()=>{throw Error(error);};await button(x.n['skill-items'],'Borrar').handlers.click();assert.equal(x.n['skill-status'].textContent,'Esa skill ya no existe');assert.equal(lists,1);assert.ok(!button(x.n['skill-items'],'Borrar'));
 }
 {
  const x=await make();x.transport.get=async()=>{throw Error('Command skills_get not found');};await button(x.n['skill-items'],'Ver').handlers.click();assert.equal(x.n['skill-status'].textContent,'Actualiza Nova para usar las skills');
 }
 {
  const fs=require('node:fs'),path=require('node:path');const css=fs.readFileSync(path.join(__dirname,'../dist/schedules.css'),'utf8');assert.match(css,/#settings-panel-skills\s*>\s*p:first-child\s*\{[^}]*margin-bottom\s*:\s*12px/);assert.match(css,/\.skill-disabled\s*\{(?=[^}]*background\s*:\s*var\(--paper\))(?=[^}]*border[^;]*:\s*[^;]*dashed[^;]*var\(--ink\))[^}]*\}/);const x=await make();await button(x.n['skill-items'],'Desactivar').handlers.click();assert.ok(all(x.n['skill-items']).some(n=>n.textContent==='Desactivada'&&n.className.includes('skill-disabled')));
 }
 console.log('skills view passed');
})().catch(e=>{console.error(e);process.exitCode=1;});
