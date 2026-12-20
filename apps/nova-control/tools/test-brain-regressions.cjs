const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
class Element {
  constructor(select = false) { this.select = select; this.handlers = {}; this.hidden = false; this.disabled = false; this.checked = false; this.textContent = ''; this.dataset = {}; this.children = []; this._value = ''; }
  get value() { return this._value; }
  set value(value) { this._value = this.select && !this.children.some(child => child.value === String(value)) ? '' : String(value); }
  replaceChildren() { this.children = []; this._value = ''; }
  appendChild(child) { this.children.push(child); if (this.select && this.children.length === 1) this._value = child.value; }
  setAttribute() {}
  insertAdjacentElement() {}
  addEventListener(name, fn) { this.handlers[name] = fn; }
  focus() { document.activeElement = this; }
}
const ids = ['open','dialog','close','widget','autostart','voice','status','persona-gentleman','persona-neutral','persona-error','input','output','refresh-devices','brain-model','brain-level','brain-apply','brain-status'];
let document;
function setup(options) {
  const nodes = Object.fromEntries(ids.map(id => [id, new Element(['brain-model','brain-level','input','output'].includes(id))]));
  nodes.dialog.hidden = true;
  document = {activeElement:nodes.open, getElementById:id => nodes[id.replace('settings-', '')], createElement:() => new Element(), addEventListener() {}};
  const window = {ComicDropdown:{create(node) { node.trigger = node; node.close = () => {}; return node; }}};
  vm.runInNewContext(fs.readFileSync(path.join(__dirname, '../dist/settings.js'), 'utf8'), {window, document, String});
  const state = {options, calls:[], getError:'', setError:'', setResult:null};
  const modal = window.Settings.create({invoke: async (name, args) => {
    state.calls.push([name, args]);
    if (name === 'settings_get') return {widget:false, voice:false, autostart:{state:'disabled'}};
    if (name === 'voice_devices') return {inputs:[], outputs:[], input:null, output:null, missing_notice:''};
    if (name === 'persona_get') return 'neutral';
    if (name === 'brain_options_get') { if (state.getError) throw state.getError; return state.options; }
    if (name === 'brain_model_set') { if (state.setError) throw state.setError; return state.setResult || args; }
  }});
  return {nodes, state, modal};
}
const tick = () => new Promise(resolve => setImmediate(resolve));
const key = (provider, id) => JSON.stringify([provider,id]);
const base = () => ({models:[{provider:'p', id:'a', name:'Alpha', reasoning:true},{provider:'p', id:'b', name:'Beta', reasoning:true}], current:{provider:'p', model:'a', level:'low'}, levels:['off','low','high']});
async function unknownCurrent() {
  const options = base(); options.current = {provider:'gone', model:'missing', level:'high'};
  const {nodes, state, modal} = setup(options); await modal.open(); await tick();
  assert.equal(nodes['brain-model'].value, key('gone','missing'));
  assert.match(nodes['brain-model'].children.find(x => x.value === key('gone','missing')).textContent, /no disponible/);
  assert.equal(nodes['brain-level'].value, 'high');
  await nodes['brain-apply'].handlers.click();
  assert.equal(JSON.stringify(state.calls.filter(x => x[0] === 'brain_model_set').at(-1)[1]), JSON.stringify({provider:'gone',model:'missing',level:'high'}));
  nodes['brain-model'].value = ''; nodes['brain-model'].handlers.change(); await nodes['brain-apply'].handlers.click();
  assert.equal(JSON.stringify(state.calls.filter(x => x[0] === 'brain_model_set').at(-1)[1]), JSON.stringify({provider:'',model:'',level:'off'}));
}
async function pendingEdit() {
  const {nodes,state,modal} = setup(base()); await modal.open(); await tick();
  nodes['brain-model'].value = key('p','b'); nodes['brain-model'].handlers.change();
  nodes['brain-level'].value = 'high'; nodes['brain-level'].handlers.change?.();
  state.options = {...base(), models:[base().models[0]], current:{provider:'p',model:'a',level:'high'}};
  modal.brainModelChanged(); await tick();
  assert.equal(nodes['brain-model'].value, key('p','b'));
  assert.match(nodes['brain-model'].children.find(x => x.value === key('p','b')).textContent, /no disponible/);
  assert.equal(nodes['brain-level'].value, 'high');
  assert.match(nodes['brain-status'].textContent, /cambiado en otro cliente/i);
  await nodes['brain-apply'].handlers.click();
  assert.equal(JSON.stringify(state.calls.filter(x => x[0] === 'brain_model_set').at(-1)[1]), JSON.stringify({provider:'p',model:'b',level:'high'}));
}
async function effortAndDefaultEdits() {
  const {nodes,state,modal} = setup(base()); await modal.open(); await tick();
  nodes['brain-level'].value = 'high'; nodes['brain-level'].handlers.change?.();
  state.options = {...base(), levels:['off','low'], current:{provider:'p',model:'a',level:'low'}};
  modal.brainModelChanged(); await tick();
  assert.equal(nodes['brain-level'].value, 'high');
  nodes['brain-model'].value = ''; nodes['brain-model'].handlers.change();
  modal.brainModelChanged(); await tick();
  assert.equal(nodes['brain-model'].value, '');
  assert.match(nodes['brain-status'].textContent, /cambiado en otro cliente/i);
  await nodes['brain-apply'].handlers.click();
  assert.equal(JSON.stringify(state.calls.filter(x => x[0] === 'brain_model_set').at(-1)[1]), JSON.stringify({provider:'',model:'',level:'off'}));
}
async function reloadFailure() {
  const {nodes,state,modal} = setup(base()); await modal.open(); await tick();
  nodes['brain-model'].value = key('p','b'); nodes['brain-model'].handlers.change();
  nodes['brain-level'].value = 'medium'; nodes['brain-level'].handlers.change?.();
  state.getError = 'El cerebro no está disponible';
  state.setResult = {provider:'p',model:'a',level:'low'};
  const before = state.calls.filter(x => x[0] === 'brain_options_get').length;
  await nodes['brain-apply'].handlers.click();
  assert.equal(state.calls.filter(x => x[0] === 'brain_options_get').length, before + 1);
  assert.equal(nodes['brain-model'].value, key('p','a'));
  assert.equal(nodes['brain-level'].value, 'low');
  assert.match(nodes['brain-status'].textContent, /p.*a.*low/i);
  assert.doesNotMatch(nodes['brain-status'].textContent, /reinici/i);
}
async function reloadLevels() {
  const {nodes,state,modal} = setup(base()); await modal.open(); await tick();
  nodes['brain-model'].value = key('p','b'); nodes['brain-model'].handlers.change();
  state.setResult = {provider:'p',model:'b',level:'xhigh'};
  state.options = {...base(), current:state.setResult, levels:['off','xhigh']};
  const before = state.calls.filter(x => x[0] === 'brain_options_get').length;
  await nodes['brain-apply'].handlers.click();
  assert.equal(state.calls.filter(x => x[0] === 'brain_options_get').length, before + 1);
  assert.deepEqual(nodes['brain-level'].children.map(child => child.value), ['off','xhigh']);
  assert.equal(nodes['brain-level'].value, 'xhigh');
}
(async () => {
  let failures = 0;
  for (const [name, run] of Object.entries({unknownCurrent,pendingEdit,effortAndDefaultEdits,reloadFailure,reloadLevels})) {
    try { await run(); console.log(`${name}: passed`); }
    catch (error) { failures++; console.error(`${name}:`, error.message); }
  }
  if (failures) process.exitCode = 1;
})().catch(error => { console.error(error); process.exitCode = 1; });
