const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
const dist = path.join(__dirname, '../dist');
const html = fs.readFileSync(path.join(dist, 'index.html'), 'utf8');
assert.match(html, /<legend>Cerebro<\/legend>/);
assert.match(html, /id="settings-brain-model"/);
assert.match(html, /id="settings-brain-level"/);
assert.match(html, /id="settings-brain-apply"/);
assert.match(fs.readFileSync(path.join(dist, 'app.js'), 'utf8'), /listen\('brain-model-changed'/);
class Element {
  constructor() { this.handlers = {}; this.hidden = false; this.disabled = false; this.checked = false; this.textContent = ''; this.dataset = {}; this.children = []; this.value = ''; }
  replaceChildren() { this.children = []; }
  appendChild(child) { this.children.push(child); }
  setAttribute() {}
  insertAdjacentElement() {}
  addEventListener(name, fn) { this.handlers[name] = fn; }
  focus() { document.activeElement = this; }
}
const ids = ['open','dialog','close','widget','autostart','voice','status','persona-gentleman','persona-neutral','persona-error','input','output','refresh-devices','brain-model','brain-level','brain-apply','brain-status'];
const nodes = Object.fromEntries(ids.map(id => [id, new Element()]));
nodes.dialog.hidden = true;
const document = {activeElement: nodes.open, getElementById: id => nodes[id.replace('settings-', '')], createElement: () => new Element(), addEventListener() {}};
const window = {ComicDropdown:{create(node) { node.trigger = node; node.close = () => {}; return node; }}};
vm.runInNewContext(fs.readFileSync(path.join(dist, 'settings.js'), 'utf8'), {window, document, String});
(async () => {
  const options = {models: [{provider:'p', id:'r', name:'Reason', reasoning:true}, {provider:'q', id:'n', name:'Plain', reasoning:false}, {provider:'q', id:'r2', name:'Other', reasoning:true}], current:{provider:'p', model:'r', level:'low'}, levels:['off','low','high'], fallback:'Usando valores de Pi'};
  options.selected = {...options.current};
  const calls = [];
  let failure = '';
  const modal = window.Settings.create({invoke: async (name, args) => {
    calls.push([name, args]);
    if (name === 'settings_get') return {widget:false, voice:false, autostart:{state:'disabled'}};
    if (name === 'voice_devices') return {inputs:[], outputs:[], input:null, output:null, missing_notice:''};
    if (name === 'persona_get') return 'neutral';
    if (name === 'brain_options_get') { if (failure) throw failure; return options; }
    if (name === 'brain_model_set') {
      if (failure) throw failure;
      options.selected = args.provider ? {...args} : null;
      return args;
    }
  }});
  await modal.open(); await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(nodes['brain-model'].children.map(x => x.textContent), ['Por defecto (usando p — r)', 'p — Reason', 'q — Plain', 'q — Other']);
  assert.deepEqual(nodes['brain-level'].children.map(x => x.value), ['off','low','high']);
  assert.match(nodes['brain-status'].textContent, /Usando valores de Pi/);
  nodes['brain-model'].value = JSON.stringify(['q','r2']); nodes['brain-model'].handlers.change();
  assert.deepEqual(nodes['brain-level'].children.map(x => x.value), ['off','minimal','low','medium','high']);
  nodes['brain-model'].value = JSON.stringify(['q','n']); nodes['brain-model'].handlers.change();
  assert.deepEqual(nodes['brain-level'].children.map(x => x.value), ['off']);
  await nodes['brain-apply'].handlers.click();
  assert.equal(JSON.stringify(calls.filter(x => x[0] === 'brain_model_set').at(-1)[1]), JSON.stringify({provider:'q', model:'n', level:'off'}));
  nodes['brain-model'].value = ''; nodes['brain-model'].handlers.change(); await nodes['brain-apply'].handlers.click();
  assert.equal(JSON.stringify(calls.filter(x => x[0] === 'brain_model_set').at(-1)[1]), JSON.stringify({provider:'', model:'', level:'off'}));
  assert.equal(nodes['brain-model'].value, '');
  assert.equal(nodes['brain-model'].children[0].textContent, 'Por defecto (usando p — r)');
  options.current = {provider:'p', model:'r', level:'high'};
  options.selected = {...options.current};
  modal.brainModelChanged(options.current);
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(nodes['brain-model'].value, JSON.stringify(['p','r']));
  assert.equal(nodes['brain-level'].value, 'high');
  options.selected = null;
  modal.brainModelChanged();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(nodes['brain-model'].value, '');
  assert.equal(nodes['brain-model'].children[0].textContent, 'Por defecto (usando p — r)');
  assert.equal(nodes['brain-level'].value, 'off');
  failure = 'brain model change in progress; retry shortly'; await nodes['brain-apply'].handlers.click();
  assert.equal(nodes['brain-status'].textContent, 'El cerebro está ocupado. Inténtalo de nuevo en un momento.');
  failure = 'brain is busy; retry shortly'; await nodes['brain-apply'].handlers.click();
  assert.equal(nodes['brain-status'].textContent, 'El cerebro está ocupado. Inténtalo de nuevo en un momento.');
  failure = 'El cerebro no está disponible'; await nodes['brain-apply'].handlers.click();
  assert.match(nodes['brain-status'].textContent, /El cerebro no está disponible/);
  console.log('brain settings tests passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
