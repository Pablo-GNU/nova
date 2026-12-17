const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const dist = path.join(__dirname, '../dist');
const html = fs.readFileSync(path.join(dist, 'index.html'), 'utf8');
const css = fs.readFileSync(path.join(dist, 'app.css'), 'utf8');
assert.match(html, /id="settings-dialog"[^>]*role="dialog"/);
assert.match(html, /class="settings-panel comic-panel"/);
assert.match(html, /id="settings-persona"[^>]*hidden/);
assert.match(css, /\.settings-switch/);
const app = fs.readFileSync(path.join(dist, 'app.js'), 'utf8');
assert.match(app, /listen\('widget-changed',\s*event\s*=>\s*settings\.widgetChanged\(event\.payload\)\)/);
class Element {
  constructor() { this.handlers = {}; this.hidden = false; this.disabled = false; this.checked = false; this.textContent = ''; this.dataset = {}; }
  set disabled(value) { if (value && typeof document !== 'undefined' && document.activeElement === this) document.activeElement = null; this._disabled = value; }
  get disabled() { return this._disabled; }
  setAttribute() {}
  addEventListener(name, fn) { this.handlers[name] = fn; }
  insertAdjacentElement(_position, element) { nodes[element.id] = element; }
  focus() { document.activeElement = this; }
}
const ids = ['settings-open','settings-dialog','settings-close','settings-widget','settings-autostart','settings-status'];
const nodes = Object.fromEntries(ids.map(id => [id, new Element()]));
nodes['settings-dialog'].hidden = true;
const document = {activeElement: nodes['settings-open'], handlers: {}, getElementById: id => nodes[id], createElement: () => new Element(), addEventListener(name, fn) { this.handlers[name] = fn; }};
const window = {};
vm.runInNewContext(fs.readFileSync(path.join(dist, 'settings.js'), 'utf8'), {window, document, String});
(async () => {
  const calls = [];
  let fail = false, savedWidget = true;
  const modal = window.Settings.create({invoke: async (name, args) => {
    calls.push([name, args]);
    if (name === 'settings_get') return {widget: savedWidget, autostart: {state: 'disabled'}};
    if (fail) throw 'No se pudo guardar.';
    if (name === 'settings_set_widget') savedWidget = args.enabled;
  }});
  await modal.open();
  assert.equal(nodes['settings-widget'].checked, true);
  assert.equal(nodes['settings-autostart'].checked, false);
  nodes['settings-widget'].focus();
  nodes['settings-widget'].checked = false;
  await nodes['settings-widget'].handlers.change();
  assert.ok(['settings-close','settings-widget','settings-autostart'].some(id => nodes[id] === document.activeElement), 'the dialog must retain keyboard focus after a toggle');
  document.handlers.keydown({key:'Escape', preventDefault(){}});
  assert.equal(nodes['settings-dialog'].hidden, true);
  await modal.open();
  assert.equal(calls[1][0], 'settings_set_widget'); assert.equal(calls[1][1].enabled, false);
  nodes['settings-autostart'].checked = true;
  await nodes['settings-autostart'].handlers.change();
  assert.equal(calls[3][0], 'settings_set_autostart'); assert.equal(calls[3][1].enabled, true);
  fail = true; nodes['settings-widget'].checked = true;
  await nodes['settings-widget'].handlers.change();
  assert.equal(nodes['settings-widget'].checked, false);
  assert.equal(nodes['settings-status'].textContent, 'No se pudo guardar.');
  document.handlers.keydown({key:'Escape', preventDefault(){}});
  assert.equal(nodes['settings-dialog'].hidden, true);
  assert.equal(document.activeElement, nodes['settings-open']);
  modal.widgetChanged(true);
  assert.equal(nodes['settings-widget'].checked, true);
  let resolveGet;
  const partial = window.Settings.create({invoke: name => name === 'settings_get' ? new Promise(resolve => { resolveGet = resolve; }) : Promise.resolve()});
  const opening = partial.open();
  nodes['settings-close'].handlers.click();
  document.handlers.keydown({key:'Escape', preventDefault(){}});
  assert.equal(nodes['settings-dialog'].hidden, false);
  resolveGet({widget: true, autostart: {error: 'No se pudo leer.'}});
  await opening;
  assert.equal(nodes['settings-widget'].disabled, false);
  assert.equal(nodes['settings-autostart'].disabled, true);
  assert.equal(nodes['settings-autostart-error'].textContent, 'No se pudo leer.');
  assert.equal(nodes['settings-status'].textContent, '');
  nodes['settings-close'].handlers.click();
  const mismatchCalls = [];
  const mismatch = window.Settings.create({invoke: async (name, args) => {
    mismatchCalls.push([name, args]);
    if (name === 'settings_get') return {widget: false, autostart: {state: 'mismatch'}};
  }});
  await mismatch.open();
  assert.equal(nodes['settings-autostart'].checked, false);
  assert.equal(nodes['settings-autostart'].disabled, false);
  assert.equal(nodes['settings-autostart-error'].textContent, 'Apunta a otra copia de Nova');
  nodes['settings-autostart'].checked = true;
  await nodes['settings-autostart'].handlers.change();
  assert.equal(mismatchCalls[1][1].enabled, true);
  assert.equal(nodes['settings-autostart-error'].textContent, '');
  nodes['settings-close'].handlers.click();
  let rejectSave;
  const pending = window.Settings.create({invoke: name => name === 'settings_get'
    ? Promise.resolve({widget: false, autostart: {state: 'disabled'}})
    : new Promise((_, reject) => { rejectSave = reject; })});
  await pending.open();
  nodes['settings-widget'].focus();
  nodes['settings-widget'].checked = true;
  const saving = nodes['settings-widget'].handlers.change();
  nodes['settings-close'].handlers.click();
  document.handlers.keydown({key:'Escape', preventDefault(){}});
  assert.equal(nodes['settings-dialog'].hidden, false);
  pending.widgetChanged(true);
  rejectSave('No se pudo guardar.');
  await saving;
  assert.equal(nodes['settings-widget'].checked, true);
  assert.equal(document.activeElement, nodes['settings-widget']);
  console.log('settings modal structure, toggles, error and focus passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
