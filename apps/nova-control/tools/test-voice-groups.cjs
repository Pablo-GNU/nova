const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const api = require('../dist/voice-groups.js');
class Element {
  constructor(tag,doc) { this.tagName=tag; this.doc=doc; this.children=[]; this.handlers={}; this.attrs={}; this.textContent=''; this.value=''; this.disabled=false; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children=nodes; }
  setAttribute(k,v) { this.attrs[k]=String(v); }
  getAttribute(k) { return this.attrs[k] ?? null; }
  addEventListener(k,fn) { this.handlers[k]=fn; }
  focus() { this.doc.activeElement=this; }
}
const all=n=>[n,...n.children.flatMap(all)];
const find=(c,p)=>all(c.element).find(p);
const text=(c,s)=>find(c,n=>n.textContent===s);
const button=(c,s)=>find(c,n=>n.tagName==='button' && all(n).some(x=>x.textContent===s));
const click=n=>{ assert(n); n.handlers.click({preventDefault(){}}); };
const input=c=>find(c,n=>n.tagName==='input');
const type=(c,v)=>{ const n=input(c); n.value=v; n.handlers.input(); };
const key=(n,k)=>{ let stopped=false; n.handlers.keydown({key:k,preventDefault(){},stopPropagation(){stopped=true;}}); return stopped; };
const data=()=>({devices:[{id:'a',name:'Altavoz',online:true,voice:true},{id:'b',name:'Dormitorio',online:false,voice:true}],groups:[{id:'g',name:'Casa',devices:['a','gone']}]});
function make(overrides={}) { const doc={createElement(tag){return new Element(tag,this);}}; const calls=[]; const changes=[]; const c=api.create({doc,load:async()=>data(),put:async v=>{calls.push(v); return data();},remove:async id=>{calls.push(id); return data();},onChange:v=>changes.push(v),...overrides}); c.setData(data()); return {c,doc,calls,changes}; }
test('list, editing missing devices, update and save',async()=>{ const {c,calls,changes}=make(); assert(text(c,'Casa')); assert(text(c,'Altavoz, gone')); assert(!text(c,'Altavoz')); assert(!text(c,'gone')); click(button(c,'Editar')); assert(text(c,'ya no existe')); assert(text(c,'sin conexión')); assert.equal(button(c,'Altavoz').getAttribute('aria-checked'),'true'); const field=input(c); assert.equal(field.getAttribute('aria-label'),'Nombre del grupo'); assert.equal(field.getAttribute('maxlength'),'40'); for(const a of ['autocomplete','autocorrect','autocapitalize']) assert.equal(field.getAttribute(a),'off'); assert.equal(field.getAttribute('spellcheck'),'false'); type(c,'  Nuevo  '); click(button(c,'Dormitorio')); c.setData({devices:[{id:'b',name:'Dormitorio',online:true}],groups:[]}); assert.equal(input(c).value,'  Nuevo  '); assert.equal(button(c,'Dormitorio').getAttribute('aria-checked'),'true'); assert(text(c,'ya no existe')); click(button(c,'Guardar grupo')); await new Promise(setImmediate); assert.deepEqual(calls,[{id:'g',name:'Nuevo',devices:['b']}]); assert.deepEqual(changes,[data()]); });
test('empty, validation, keyboard cancel and enter',async()=>{ const {c,calls}=make(); c.setData({devices:data().devices,groups:[]}); assert(text(c,'Todavía no hay grupos.')); click(button(c,'Nuevo grupo')); click(button(c,'Guardar grupo')); assert(text(c,'Escribe un nombre')); type(c,'Grupo'); key(input(c),'Enter'); assert(text(c,'Elige al menos un dispositivo')); click(button(c,'Altavoz')); key(input(c),'Enter'); await new Promise(setImmediate); assert.deepEqual(calls,[{name:'Grupo',devices:['a']}]); click(button(c,'Nuevo grupo')); assert(key(input(c),'Escape')); assert(!input(c)); });
test('busy, errors and delete confirmation',async()=>{ let reject; const {c,doc,calls}=make({put:v=>{calls.push(v); return new Promise((_,r)=>{reject=r;});}}); click(button(c,'Editar')); const save=button(c,'Guardar grupo'); click(save); click(save); assert.equal(calls.length,1); assert(all(c.element).filter(n=>n.tagName==='button'||n.tagName==='input').every(n=>n.disabled)); reject(new Error('Falló')); await new Promise(setImmediate); assert.equal(find(c,n=>n.getAttribute('role')==='alert').textContent,'Falló'); assert(input(c)); click(button(c,'Cancelar')); click(button(c,'Borrar')); assert(text(c,'¿Borrar este grupo? Se quitará de las tareas que lo usan.')); assert.equal(doc.activeElement.textContent,'Cancelar'); click(button(c,'Cancelar')); click(button(c,'Borrar')); const confirm=all(c.element).filter(n=>n.tagName==='button' && n.textContent==='Borrar').at(-1); click(confirm); await new Promise(setImmediate); assert.equal(calls.at(-1),'g'); });
test('refresh and remove error keep confirmation',async()=>{ const {c}=make({remove:async()=>{throw new Error('No se pudo borrar');}}); await c.refresh(); click(button(c,'Borrar')); click(all(c.element).filter(n=>n.tagName==='button' && n.textContent==='Borrar').at(-1)); await new Promise(setImmediate); assert(text(c,'¿Borrar este grupo? Se quitará de las tareas que lo usan.')); assert.equal(find(c,n=>n.getAttribute('role')==='alert').textContent,'No se pudo borrar'); });
test('styles and safe DOM',()=>{ const js=fs.readFileSync(require.resolve('../dist/voice-groups.js'),'utf8'); const css=fs.readFileSync(require.resolve('../dist/voice-groups.css'),'utf8'); assert(!js.includes('innerHTML')); assert.match(css,/min-height\s*:\s*44px/); assert.match(css,/:focus-visible/); assert.match(css,/overflow-wrap\s*:\s*anywhere/); });
