const {test} = require('node:test');
const assert = require('node:assert/strict');
const editor = require('../dist/task-editor.js');
class Element {
  constructor(tag, doc) { this.tagName=tag; this.doc=doc; this.children=[]; this.handlers={}; this.attrs={}; this.value=''; this.textContent=''; this.disabled=false; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children=nodes; }
  setAttribute(k,v) { this.attrs[k]=String(v); }
  getAttribute(k) { return this.attrs[k] ?? null; }
  addEventListener(k,fn) { this.handlers[k]=fn; }
  focus() { this.doc.activeElement=this; }
}
const all = n => [n,...n.children.flatMap(all)];
const find = (e,p) => all(e.element).find(p);
const button = (e,s) => find(e,n=>n.tagName==='button' && n.textContent.includes(s));
const click = n => { assert(n); n.handlers.click({preventDefault(){}}); };
test('multiple targets, group coverage, unknown target and wire shape',()=>{
  const doc={createElement:tag=>new Element(tag,doc)}, calls=[];
  const e=editor.create({doc,parts:['where'],multiple:true,targets:[{kind:'group',id:'g',name:'Planta baja',devices:['a','b']},{kind:'device',id:'a',name:'Salón',online:true,voice:true},{kind:'device',id:'b',name:'Cocina',online:false,voice:true}],task:{name:'T',instruction:'I',cron:'* * * * *',deliver:{conversation:true,voice_targets:[{device:'missing'}]}},onSave:x=>calls.push(x)});
  assert(button(e,'ya no existe'));
  click(button(e,'Planta baja'));
  const covered=button(e,'Salón'); assert.equal(covered.disabled,true); assert.equal(covered.getAttribute('aria-checked'),'true');
  click(button(e,'ya no existe'));
  click(button(e,'Guardar'));
  assert.deepEqual(calls[0].deliver.voice_targets,[{group:'g'}]);
});
