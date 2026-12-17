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
class Element {
  constructor() { this.handlers = {}; this.hidden = false; this.disabled = false; this.checked = false; this.textContent = ''; this.dataset = {}; }
  addEventListener(name, fn) { this.handlers[name] = fn; }
  focus() { document.activeElement = this; }
}
const ids = ['settings-open','settings-dialog','settings-close','settings-widget','settings-autostart','settings-status'];
const nodes = Object.fromEntries(ids.map(id => [id, new Element()]));
nodes['settings-dialog'].hidden = true;
const document = {activeElement: nodes['settings-open'], getElementById: id => nodes[id]};
const window = {};
vm.runInNewContext(fs.readFileSync(path.join(dist, 'settings.js'), 'utf8'), {window, document, String});
(async () => {
  const calls = [];
  let fail = false;
  const modal = window.Settings.create({invoke: async (name, args) => {
    calls.push([name, args]);
    if (name === 'settings_get') return {widget: true, autostart: false};
    if (fail) throw 'No se pudo guardar.';
  }});
  await modal.open();
  assert.equal(nodes['settings-widget'].checked, true);
  assert.equal(nodes['settings-autostart'].checked, false);
  nodes['settings-widget'].checked = false;
  await nodes['settings-widget'].handlers.change();
  assert.equal(calls[1][0], 'settings_set_widget'); assert.equal(calls[1][1].enabled, false);
  nodes['settings-autostart'].checked = true;
  await nodes['settings-autostart'].handlers.change();
  assert.equal(calls[2][0], 'settings_set_autostart'); assert.equal(calls[2][1].enabled, true);
  fail = true; nodes['settings-widget'].checked = true;
  await nodes['settings-widget'].handlers.change();
  assert.equal(nodes['settings-widget'].checked, false);
  assert.equal(nodes['settings-status'].textContent, 'No se pudo guardar.');
  nodes['settings-dialog'].handlers.keydown({key:'Escape', preventDefault(){}});
  assert.equal(nodes['settings-dialog'].hidden, true);
  assert.equal(document.activeElement, nodes['settings-open']);
  console.log('settings modal structure, toggles, error and focus passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
