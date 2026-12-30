const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const card = require('../dist/question-card.js');
class Element {
  constructor(tag) { this.tagName=tag; this.children=[]; this.handlers={}; this.attrs={}; this.textContent=''; this.value=''; this.disabled=false; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children=nodes; }
  setAttribute(k,v) { this.attrs[k]=String(v); }
  getAttribute(k) { return this.attrs[k] ?? null; }
  addEventListener(k,fn) { this.handlers[k]=fn; }
  focus() {}
}
const all = n => [n,...n.children.flatMap(all)];
const find = (c,p) => all(c.node).find(p);
const byText = (c,s) => find(c,n=>n.textContent===s);
const button = (c,s) => find(c,n=>n.tagName==='button' && all(n).some(x=>x.textContent===s));
const click = n => { assert(n); n.handlers.click({preventDefault(){}}); };
const type = (n,v) => { assert(n); n.value=v; n.handlers.input(); };
const enter = n => n.handlers.keydown({key:'Enter',preventDefault(){}});
const question = (extra={}) => ({key:'k',title:'Título',options:['A','B','C'],question:{multi:true,header:'Cabecera',text:'Pregunta',descriptions:['Desc A',null,'Larga'],checked:[false,false,false],free_text:true,position:2,total:3,...extra}});
function make(ask) { const calls=[]; const errors=[]; const doc={createElement:tag=>new Element(tag)}; const c=card.create(doc,{onSubmit:v=>calls.push(v),onError:e=>errors.push(e)}); c.update(ask); return {c,calls,errors}; }
const field = c => find(c,n=>n.tagName==='input');
test('multi selection, count, initial checked and ordered submission',()=>{ const {c,calls}=make(question({checked:[false,true,false]})); assert(byText(c,'Cabecera')); assert(byText(c,'2 de 3')); assert(byText(c,'Pregunta')); assert(byText(c,'Desc A')); assert(byText(c,'Puedes elegir varias')); assert.equal(button(c,'B').getAttribute('aria-checked'),'true'); assert(button(c,'Responder · 1')); click(button(c,'C')); click(button(c,'A')); assert.equal(calls.length,0); assert(button(c,'Responder · 3')); click(button(c,'Responder · 3')); assert.deepEqual(calls,[{values:['A','B','C'],value:''}]); });
test('multi free text, empty validation and all-selected restriction',()=>{ const {c,calls}=make(question()); assert(button(c,'Responder').disabled); click(button(c,'Añadir otra respuesta')); type(field(c),'  extra  '); click(button(c,'Responder')); assert.deepEqual(calls,[{values:[],value:'extra'}]); c.setBusy(false); for(const s of ['A','B','C']) click(button(c,s)); assert(field(c).disabled); assert(byText(c,'Con todas marcadas no se puede añadir texto.')); click(button(c,'Responder · 3')); assert.deepEqual(calls[1],{values:['A','B','C'],value:''}); });
test('single choice and free text with Enter',()=>{ const {c,calls}=make(question({multi:false})); click(button(c,'B')); assert.deepEqual(calls,[{values:['B'],value:''}]); c.setBusy(false); click(button(c,'Otra respuesta…')); type(field(c),' respuesta '); enter(field(c)); assert.deepEqual(calls[1],{values:[],value:' respuesta '}); });
test('old server sends legacy value',()=>{ const {c,calls}=make({key:'old',title:'Vieja',options:['Sí','No']}); click(button(c,'Sí')); assert.deepEqual(calls,[{values:null,value:'Sí'}]); });
test('same key preserves state; new key resets',()=>{ const ask=question(); const {c}=make(ask); click(button(c,'C')); click(button(c,'Añadir otra respuesta')); type(field(c),'borrador'); c.update({...ask}); assert.equal(button(c,'C').getAttribute('aria-checked'),'true'); assert.equal(field(c).value,'borrador'); c.update({...ask,key:'next'}); assert.equal(button(c,'C').getAttribute('aria-checked'),'false'); click(button(c,'Añadir otra respuesta')); assert.equal(field(c).value,''); });
test('busy and double press; error unlocks',()=>{ const {c,calls}=make(question({multi:false})); const a=button(c,'A'); click(a); click(a); assert.equal(calls.length,1); assert(byText(c,'Enviando…')); c.setError('Falló'); assert.equal(find(c,n=>n.getAttribute('role')==='alert').textContent,'Falló'); click(button(c,'B')); assert.equal(calls.length,2); c.setBusy(false); c.setBusy(true); click(button(c,'A')); assert.equal(calls.length,2); c.setBusy(false); click(button(c,'A')); assert.equal(calls.length,3); });
test('answered is read-only and text is literal',()=>{ const {c,calls}=make({...question(),answered:{values:['A','C'],text:'<b>extra</b>'}}); assert(byText(c,'Has respondido: A, C')); assert(byText(c,'<b>extra</b>')); assert.equal(all(c.node).filter(n=>n.tagName==='button').length,0); assert.equal(calls.length,0); assert(!fs.readFileSync(require.resolve('../dist/question-card.js'),'utf8').includes('innerHTML')); });
