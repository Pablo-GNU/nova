const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const dist = path.join(__dirname, '../dist');
const html = fs.readFileSync(path.join(dist, 'index.html'), 'utf8');
for (const id of ['input', 'output', 'brain-model', 'brain-level']) {
  assert.match(html, new RegExp(`<button[^>]*id="settings-${id}"`), `${id} must be a custom dropdown trigger`);
}
assert.ok(fs.existsSync(path.join(dist, 'dropdown.js')), 'comic dropdown component must exist');
class Element {
  constructor(tag = 'div') { this.tag = tag; this.children = []; this.handlers = {}; this.attributes = {}; this.hidden = false; this.disabled = false; this.textContent = ''; this.value = ''; this.parentNode = null; }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  getAttribute(name) { return this.attributes[name]; }
  removeAttribute(name) { delete this.attributes[name]; }
  addEventListener(name, fn) { (this.handlers[name] ||= []).push(fn); }
  fire(name, event = {}) { event.target ||= this; event.preventDefault ||= () => {event.prevented = true;}; event.stopPropagation ||= () => {event.stopped = true;}; for (const fn of this.handlers[name] || []) fn(event); return event; }
  appendChild(child) { child.parentNode = this; this.children.push(child); return child; }
  replaceChildren(...children) { this.children = []; children.forEach(child => this.appendChild(child)); }
  insertAdjacentElement(_where, child) { this.parentNode.appendChild(child); }
  contains(node) { return node === this || this.children.some(child => child.contains(node)); }
  focus() { document.activeElement = this; }
  scrollIntoView() {}
}
const document = new Element('document'); document.createElement = tag => new Element(tag); document.activeElement = null;
const window = {};
vm.runInNewContext(fs.readFileSync(path.join(dist, 'dropdown.js'), 'utf8'), {window, document, Date});
const root = new Element(), trigger = root.appendChild(new Element('button'));
trigger.id = 'test-model';
const control = window.ComicDropdown.create(trigger);
const make = (value, label, group) => {const option = new Element('option'); option.value = value; option.textContent = label; option.group = group; return option;};
control.appendChild(make('', 'Por defecto'));
control.appendChild(make('a', 'Alfa', 'Proveedor A'));
control.appendChild(make('b', 'Beta', 'Proveedor B'));
control.value = 'a';
let changes = 0; control.addEventListener('change', () => changes++);
assert.equal(trigger.getAttribute('aria-haspopup'), 'listbox');
assert.equal(trigger.getAttribute('aria-expanded'), 'false');
trigger.fire('click');
const list = root.children[1];
assert.equal(list.getAttribute('role'), 'listbox');
assert.equal(trigger.getAttribute('aria-expanded'), 'true');
const options = list.children.flatMap(child => child.getAttribute('role') === 'group' ? child.children : [child]);
assert.deepEqual(options.filter(x => x.getAttribute('role') === 'option').map(x => x.textContent), ['Por defecto', 'Alfa', 'Beta']);
assert.equal(list.children.filter(child => child.getAttribute('role') === 'group').length, 2);
options.find(x => x.textContent === 'Beta').fire('click');
assert.equal(control.value, 'b'); assert.equal(changes, 1); assert.equal(trigger.getAttribute('aria-expanded'), 'false'); assert.equal(document.activeElement, trigger);
trigger.fire('keydown', {key:'ArrowUp'}); trigger.fire('keydown', {key:'ArrowUp'}); trigger.fire('keydown', {key:'Enter'});
assert.equal(control.value, 'a'); assert.equal(changes, 2); assert.equal(document.activeElement, trigger);
trigger.fire('click'); trigger.fire('keydown', {key:'Escape'}); assert.equal(control.value, 'a'); assert.equal(trigger.getAttribute('aria-expanded'), 'false'); assert.equal(document.activeElement, trigger);
trigger.fire('click'); trigger.fire('keydown', {key:'b'}); trigger.fire('keydown', {key:'Enter'}); assert.equal(control.value, 'b');
trigger.fire('click'); document.fire('pointerdown', {target:new Element()}); assert.equal(trigger.getAttribute('aria-expanded'), 'false'); assert.equal(document.activeElement, trigger);
control.disabled = true; trigger.fire('click'); assert.equal(trigger.getAttribute('aria-expanded'), 'false');
(async () => {
  const ids = ['open','dialog','close','widget','autostart','voice','status','persona-gentleman','persona-neutral','persona-error','input','output','refresh-devices','brain-model','brain-level','brain-apply','brain-status'];
  const nodes = Object.fromEntries(ids.map(id => [id, new Element()]));
  for (const [id, node] of Object.entries(nodes)) { node.id = `settings-${id}`; node.dataset = {}; new Element().appendChild(node); }
  nodes.dialog.hidden = true; document.getElementById = id => nodes[id.replace('settings-', '')];
  vm.runInNewContext(fs.readFileSync(path.join(dist, 'settings.js'), 'utf8'), {window, document, String});
  const models = [{provider:'p', id:'a', name:'Alfa', reasoning:true}, {provider:'q', id:'b', name:'Beta', reasoning:false}, {provider:'p', id:'c', name:'Charlie', reasoning:true}];
  const options = {models, current:{provider:'p',model:'a',level:'low'}, levels:['off','low'], selected:{provider:'p',model:'a',level:'low'}};
  const calls = [];
  const modal = window.Settings.create({invoke:async (name, args) => {
    calls.push([name,args]);
    if (name === 'settings_get') return {widget:false,voice:false,autostart:{state:'disabled'}};
    if (name === 'voice_devices') return {inputs:['Mic'],outputs:[],input:null,output:null,missing_notice:''};
    if (name === 'persona_get') return 'neutral';
    if (name === 'brain_options_get') return options;
    if (name === 'brain_model_set') return args;
  }});
  await modal.open(); await new Promise(resolve => setImmediate(resolve));
  const model = nodes['brain-model'], listbox = model.parentNode.children[1];
  assert.equal(model.textContent, 'p — Alfa');
  assert.equal(listbox.children[0].textContent, 'Por defecto (usando p — a)');
  const groups = listbox.children.filter(child => child.getAttribute('role') === 'group');
  assert.deepEqual(groups.map(group => group.getAttribute('aria-label')), ['p','q']);
  assert.equal(groups[0].children.filter(child => child.getAttribute('role') === 'option').length, 2);
  model.fire('click'); groups[1].children.find(child => child.getAttribute('role') === 'option').fire('click');
  assert.equal(model.textContent, 'q — Beta');
  assert.equal(nodes['brain-level'].disabled, false);
  modal.brainModelChanged(); await new Promise(resolve => setImmediate(resolve));
  assert.equal(model.textContent, 'q — Beta', 'external refresh preserves pending edit');
  assert.match(nodes['brain-status'].textContent, /selección pendiente se conserva/);
  await nodes['brain-apply'].handlers.click[0]();
  assert.equal(JSON.stringify(calls.filter(call => call[0] === 'brain_model_set').at(-1)[1]), JSON.stringify({provider:'q',model:'b',level:'off'}));
  nodes.input.fire('click');
  nodes.input.parentNode.children[1].children.find(child => child.textContent === 'Mic').fire('click');
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls.find(call => call[0] === 'settings_set_voice_input')[1].name, 'Mic');
  assert.equal(document.activeElement, nodes.input);
  console.log('comic dropdown integration preserves settings and pending brain selection');
})().catch(error => { console.error(error); process.exitCode = 1; });
console.log('comic settings dropdown mouse, keyboard, type-ahead and dismissal passed');
