const {test} = require('node:test');
const assert = require('node:assert/strict');
const editor = require('../dist/task-editor.js');
const fs = require('node:fs');
class Element {
  constructor(tag, doc) { this.tagName = tag; this.doc = doc; this.children = []; this.handlers = {}; this.attrs = {}; this.value = ''; this.textContent = ''; this.disabled = false; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute(k,v) { this.attrs[k] = String(v); }
  getAttribute(k) { return this.attrs[k] ?? null; }
  addEventListener(k,fn) { this.handlers[k] = fn; }
  focus() { this.doc.activeElement = this; }
}
const all = n => [n, ...n.children.flatMap(all)];
const find = (e, p) => all(e.element).find(p);
const button = (e, s) => find(e, n => n.tagName === 'button' && (n.textContent === s || n.getAttribute('aria-label') === s || n.children.some(c => c.className === 'task-editor-copy' && c.textContent + c.children.map(x => x.textContent).join('') === s)));
const click = n => { assert(n); n.handlers.click({preventDefault(){}}); };
const input = (e, s) => find(e, n => n.getAttribute('aria-label') === s);
const task = {name:'Tarea', instruction:'Haz algo', cron:'*/30 * * * *', deliver:{conversation:true, ntfy:false, voice_devices:[]}};
function make(opts = {}) { const doc = {createElement: tag => new Element(tag, doc)}; const calls = []; const e = editor.create({doc, task, parts:['when','what','where'], targets:[], onSave:x=>calls.push(x), onCancel:()=>calls.push('cancel'), ...opts}); return {e,calls,doc}; }
test('target row styles and single column', () => {
  const css=fs.readFileSync(require.resolve('../dist/task-editor.css'),'utf8');
  const rule=css.match(/([^{}]*\.task-editor-targets\s+\.task-editor-toggle[^{}]*)\{([^{}]*)\}/);
  assert(rule); for (const property of [/width\s*:\s*100%/,/border\s*:\s*2px solid/,/box-shadow\s*:\s*none/,/padding\s*:\s*6px 10px/,/min-height\s*:\s*44px/]) assert.match(rule[2],property);
  assert.match(css,/\.task-editor-grid\.task-editor-single\s*\{[^}]*grid-template-columns\s*:\s*1fr\s*[;}]/);
  for (const part of ['when','what','where']) { const {e}=make({parts:[part]}); const grid=find(e,n=>n.className?.includes('task-editor-grid')); assert(grid.className.includes('task-editor-single')); assert.equal(grid.children.length,1); }
  assert(!find(make().e,n=>n.className?.includes('task-editor-single')));
});
test('target descriptions are separate muted spans', () => {
  const {e}=make({parts:['where'],multiple:true,typed:true,task:{...task,deliver:{voice_targets:[{group:'g'}]}},targets:[{kind:'group',id:'g',name:'Casa',devices:['a','b']},{kind:'device',id:'a',name:'A'},{kind:'device',id:'c',name:'C',online:false},{kind:'device',id:'d',name:'D',voice:false},{kind:'device',id:'e',name:'E',this_device:true}]});
  for (const [name,suffix] of [['Casa',' · 2 dispositivos'],['A',' · incluido en Casa'],['C',' · sin conexión'],['D',' · voz desactivada'],['E',' · este dispositivo']]) { const row=button(e,name+suffix); assert(row); assert(all(row).some(n=>n.tagName==='span' && n.className==='task-editor-muted' && n.textContent===suffix)); }
  assert(button(e,'A · incluido en Casa').disabled);
});
test('new defaults and validation', () => { const {e,calls,doc}=make({task:null}); click(button(e,'Guardar')); assert.equal(calls.length,0); assert.equal(doc.activeElement, input(e,'Nombre')); input(e,'Nombre').value='Nueva'; input(e,'Qué tiene que hacer').value='Hazlo'; click(button(e,'Guardar')); assert.equal(calls[0].cron,'*/30 * * * *'); assert.equal(calls[0].deliver.conversation,true); });
test('schedule kinds round trip and validation', () => { for (const cron of ['*/15 * * * *','0 */4 * * *','30 7 * * *','45 8 * * 1,3','3 4 5 6 *']) { const {e,calls}=make({task:{...task,cron}}); click(button(e,'Guardar')); assert.equal(calls[0].cron,cron); } const {e,calls}=make(); click(button(e,'Cada día')); input(e,'Hora').value='25:00'; input(e,'Hora').handlers.input(); click(button(e,'Guardar'));  assert.equal(calls.length,0); });
test('where preserves unknown cron and voice ids; single and multiple', () => { for (const multiple of [false,true]) { const {e,calls}=make({parts:['where'],multiple, task:{...task,cron:'custom cron stays as is',deliver:{conversation:false,ntfy:false,voice_devices:['unknown']}},targets:[{id:'a',name:'A',online:false},{id:'b',name:'B',online:true}]}); assert(button(e,'unknown')); click(button(e,'A · sin conexión')); click(button(e,'B')); click(button(e,'Guardar')); assert.equal(calls[0].cron,'custom cron stays as is'); assert.deepEqual(calls[0].deliver.voice_devices,multiple?['unknown','a','b']:['b']); } });
test('keyboard, busy and subset', () => { const {e,calls}=make({parts:['what']}); assert(!input(e,'Nombre')); e.setBusy(true); click(button(e,'Guardar')); assert.equal(calls.length,0); e.setBusy(false); input(e,'Qué tiene que hacer').value='Otra'; e.element.handlers.keydown({key:'Enter',target:{tagName:'INPUT'},preventDefault(){}}); assert.equal(calls[0].instruction,'Otra'); e.element.handlers.keydown({key:'Escape',target:{},preventDefault(){}}); assert.equal(calls[1],'cancel'); e.setError('Error'); assert(find(e,n=>n.textContent==='Error')); });
