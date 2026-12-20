const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const dist = path.join(__dirname, '../dist');
const html = fs.readFileSync(path.join(dist, 'index.html'), 'utf8');
const css = fs.readFileSync(path.join(dist, 'app.css'), 'utf8');
assert.match(html, /id="settings-dialog"[^>]*role="dialog"/);
assert.match(html, /class="settings-panel comic-panel"/);
assert.match(html, /Personalidad del cerebro/);
assert.match(html, /Respuestas habladas/);
assert.match(html, /Micrófono/);
assert.match(html, /Altavoz/);
assert.match(html, /id="settings-input"/);
assert.match(html, /id="settings-output"/);
assert.match(fs.readFileSync(path.join(dist, 'settings.js'), 'utf8'), /Predeterminado del sistema/);
assert.match(html, /id="settings-voice"[^>]*type="checkbox"/);
assert.match(html, /id="settings-persona-gentleman"[^>]*type="radio"/);
assert.match(html, /id="settings-persona-neutral"[^>]*type="radio"/);
assert.match(html, /Se aplica al terminar la respuesta en curso\./);
assert.match(css, /\.settings-switch/);
const app = fs.readFileSync(path.join(dist, 'app.js'), 'utf8');
assert.match(app, /listen\('widget-changed',\s*event\s*=>\s*settings\.widgetChanged\(event\.payload\)\)/);
assert.match(app, /listen\('settings-voice-rejected',\s*event\s*=>\s*settings\.voiceRejected\(event\.payload\.message\)\)/);
class Element {
  constructor() { this.handlers = {}; this.hidden = false; this.disabled = false; this.checked = false; this.textContent = ''; this.dataset = {}; this.children = []; this.value = ''; }
  replaceChildren() { this.children = []; }
  appendChild(child) { this.children.push(child); }
  set disabled(value) { if (value && typeof document !== 'undefined' && document.activeElement === this) document.activeElement = null; this._disabled = value; }
  get disabled() { return this._disabled; }
  setAttribute() {}
  addEventListener(name, fn) { this.handlers[name] = fn; }
  insertAdjacentElement(_position, element) { nodes[element.id] = element; }
  focus() { document.activeElement = this; }
}
const ids = ['settings-core-alternative','settings-core-alternative-save','settings-widget-row','settings-autostart-row','settings-open','settings-dialog','settings-close','settings-widget','settings-autostart','settings-voice','settings-status','settings-persona-gentleman','settings-persona-neutral','settings-persona-error','settings-input','settings-output','settings-refresh-devices','settings-brain-model','settings-brain-level','settings-brain-apply','settings-brain-status'];
const nodes = Object.fromEntries(ids.map(id => [id, new Element()]));
nodes['settings-dialog'].hidden = true;
const document = {activeElement: nodes['settings-open'], handlers: {}, getElementById: id => nodes[id], createElement: () => new Element(), addEventListener(name, fn) { this.handlers[name] = fn; }};
const window = {ComicDropdown:{create(node) { node.trigger = node; node.close = () => {}; return node; }}};
vm.runInNewContext(fs.readFileSync(path.join(dist, 'settings.js'), 'utf8'), {window, document, String});
(async () => {
  const calls = [];
  let fail = false, savedWidget = true, savedAddress = '';
  const modal = window.Settings.create({invoke: async (name, args) => {
    calls.push([name, args]);
    if (name === 'settings_get') return {widget: savedWidget, voice: false, core_alternative: savedAddress, alternative_error: 'No se pudo leer la dirección.', autostart: {state: 'disabled'}};
    if (name === 'settings_set_core_alternative') {
      if (args.address && !/^\d+\.\d+\.\d+\.\d+:\d+$/.test(args.address)) throw 'Dirección inválida. Usa host:puerto.';
      savedAddress = args.address; return;
    }
    if (name === 'voice_devices') return {inputs: ['Mic A'], outputs: ['Speaker A'], input: 'Mic A', output: 'missing', input_error: null, output_error: null, missing_notice: 'fallback notice'};
    if (name === 'persona_get') return 'gentleman';
    if (fail === 'sync' && name === 'settings_set_voice') throw 'No se pudo aplicar ahora; se aplicará al reconectar.';
    if (fail) throw 'No se pudo guardar.';
    if (name === 'settings_set_widget') savedWidget = args.enabled;
  }});
  await modal.open();
  assert.equal(nodes['settings-core-alternative-error'].textContent, 'No se pudo leer la dirección.');
  assert.equal(nodes['settings-widget'].checked, true);
  assert.equal(nodes['settings-widget-row'].hidden, false);
  assert.equal(nodes['settings-autostart-row'].hidden, false);
  assert.equal(nodes['settings-autostart'].checked, false);
  assert.equal(nodes['settings-voice'].checked, false);
  assert.deepEqual(nodes['settings-input'].children.map(option => [option.value, option.textContent]), [['default', 'Predeterminado del sistema'], ['Mic A', 'Mic A']]);
  assert.equal(nodes['settings-input'].value, 'Mic A');
  assert.equal(nodes['settings-output'].value, 'missing');
  assert.deepEqual(nodes['settings-output'].children.map(option => [option.value, option.textContent]), [['default', 'Predeterminado del sistema'], ['Speaker A', 'Speaker A'], ['missing', 'missing (no disponible)']]);
  assert.equal(nodes['settings-status'].textContent, 'fallback notice');
  nodes['settings-core-alternative'].value = 'bad';
  await nodes['settings-core-alternative-save'].handlers.click();
  assert.equal(savedAddress, '');
  assert.equal(nodes['settings-status'].textContent, 'Dirección inválida. Usa host:puerto.');
  nodes['settings-core-alternative'].value = '100.64.0.1:7443';
  await nodes['settings-core-alternative-save'].handlers.click();
  assert.equal(savedAddress, '100.64.0.1:7443');
  assert.equal(nodes['settings-core-alternative-error'].textContent, '');
  assert.equal(calls.filter(call => call[0] === 'settings_set_core_alternative').at(-1)[1].address, savedAddress);
  nodes['settings-output'].value = 'default';
  await nodes['settings-output'].handlers.change();
  assert.equal(calls.find(call => call[0] === 'settings_set_voice_output')[1].name, null);
  nodes['settings-input'].value = 'default';
  await nodes['settings-input'].handlers.change();
  assert.equal(calls.find(call => call[0] === 'settings_set_voice_input')[1].name, null);
  nodes['settings-output'].value = 'Speaker A';
  await nodes['settings-output'].handlers.change();
  assert.equal(calls.filter(call => call[0] === 'settings_set_voice_output').at(-1)[1].name, 'Speaker A');
  nodes['settings-voice'].checked = true;
  await nodes['settings-voice'].handlers.change();
  assert.equal(calls.find(call => call[0] === 'settings_set_voice')[1].enabled, true);
  nodes['settings-voice'].checked = false;
  fail = 'sync';
  await nodes['settings-voice'].handlers.change();
  assert.equal(nodes['settings-voice'].checked, false, 'persisted value survives local sync failure');
  assert.equal(nodes['settings-status'].textContent, 'No se pudo aplicar ahora; se aplicará al reconectar.');
  fail = false;
  modal.voiceRejected('Tu Nova no puede hablar en este equipo.');
  assert.equal(nodes['settings-voice'].checked, false);
  assert.equal(nodes['settings-status'].textContent, 'Tu Nova no puede hablar en este equipo.');
  nodes['settings-widget'].focus();
  nodes['settings-widget'].checked = false;
  await nodes['settings-widget'].handlers.change();
  assert.ok(['settings-close','settings-widget','settings-autostart'].some(id => nodes[id] === document.activeElement), 'the dialog must retain keyboard focus after a toggle');
  document.handlers.keydown({key:'Escape', preventDefault(){}});
  assert.equal(nodes['settings-dialog'].hidden, true);
  await modal.open();
  assert.equal(calls.find(call => call[0] === 'settings_set_widget')[1].enabled, false);
  nodes['settings-autostart'].checked = true;
  await nodes['settings-autostart'].handlers.change();
  assert.equal(calls.find(call => call[0] === 'settings_set_autostart')[1].enabled, true);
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
  const partial = window.Settings.create({invoke: name => name === 'settings_get' ? new Promise(resolve => { resolveGet = resolve; }) : Promise.resolve(name === 'voice_devices' ? {inputs: [], outputs: [], input: null, output: null, missing_notice: 'fallback notice'} : 'gentleman')});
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
    if (name === 'persona_get') return 'gentleman';
  }});
  await mismatch.open();
  assert.equal(nodes['settings-autostart'].checked, false);
  assert.equal(nodes['settings-autostart'].disabled, false);
  assert.equal(nodes['settings-autostart-error'].textContent, 'Apunta a otra copia de Nova');
  nodes['settings-autostart'].checked = true;
  await nodes['settings-autostart'].handlers.change();
  assert.equal(mismatchCalls.find(call => call[0] === 'settings_set_autostart')[1].enabled, true);
  assert.equal(nodes['settings-autostart-error'].textContent, '');
  nodes['settings-close'].handlers.click();
  let rejectSave;
  const pending = window.Settings.create({invoke: name => name === 'settings_get'
    ? Promise.resolve({widget: false, autostart: {state: 'disabled'}})
    : name === 'persona_get' ? Promise.resolve('gentleman') : new Promise((_, reject) => { rejectSave = reject; })});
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
  nodes['settings-close'].handlers.click();
  let resolvePersona, rejectPersona;
  const personaCalls = [];
  const personaModal = window.Settings.create({invoke: (name, args) => {
    personaCalls.push([name, args]);
    if (name === 'settings_get') return Promise.resolve({widget: false, autostart: {state: 'disabled'}});
    if (name === 'persona_get') return new Promise(resolve => { resolvePersona = resolve; });
    if (name === 'persona_set') return new Promise((_, reject) => { rejectPersona = reject; });
  }});
  const personaOpening = personaModal.open();
  assert.equal(nodes['settings-persona-gentleman'].disabled, true);
  assert.equal(nodes['settings-persona-neutral'].disabled, true);
  await Promise.resolve();
  resolvePersona('gentleman'); await personaOpening;
  assert.equal(nodes['settings-persona-gentleman'].checked, true);
  assert.equal(nodes['settings-persona-neutral'].disabled, false);
  nodes['settings-persona-neutral'].checked = true;
  const savingPersona = nodes['settings-persona-neutral'].handlers.change();
  assert.equal(personaCalls.at(-1)[0], 'persona_set');
  assert.equal(personaCalls.at(-1)[1].persona, 'neutral');
  rejectPersona('offline'); await savingPersona;
  assert.equal(nodes['settings-persona-gentleman'].checked, true);
  assert.equal(nodes['settings-persona-neutral'].checked, false);
  assert.equal(nodes['settings-persona-error'].textContent, 'No se pudo cambiar la personalidad. Inténtalo de nuevo.');
  personaModal.personaChanged('neutral');
  assert.equal(nodes['settings-persona-neutral'].checked, true);
  nodes['settings-brain-apply'].focus();
  document.handlers.keydown({key:'Tab', preventDefault(){}});
  assert.equal(document.activeElement, nodes['settings-close']);
  nodes['settings-close'].handlers.click();
  let finishVoiceSave;
  const voiceRace = window.Settings.create({invoke: name => name === 'settings_get'
    ? Promise.resolve({widget: false, voice: false, autostart: {state: 'disabled'}})
    : name === 'persona_get' ? Promise.resolve('gentleman') : new Promise(resolve => { finishVoiceSave = resolve; })});
  await voiceRace.open();
  nodes['settings-voice'].checked = true;
  const voiceSaving = nodes['settings-voice'].handlers.change();
  voiceRace.voiceRejected('Tu Nova no puede hablar en este equipo.');
  finishVoiceSave(); await voiceSaving;
  assert.equal(nodes['settings-voice'].checked, false, 'rejection wins over pending save');
  nodes['settings-close'].handlers.click();
  voiceRace.voiceRejected('Tu Nova no puede hablar en este equipo.');
  await voiceRace.open();
  assert.equal(nodes['settings-status'].textContent, 'Tu Nova no puede hablar en este equipo.');
  nodes['settings-close'].handlers.click();
  let finishLoad;
  const independent = window.Settings.create({invoke: name => name === 'persona_get'
    ? new Promise(resolve => { finishLoad = resolve; })
    : Promise.resolve({widget: true, autostart: {state: 'disabled'}})});
  const independentOpen = independent.open();
  await independentOpen;
  assert.equal(nodes['settings-widget'].disabled, false, 'local settings must not wait for persona');
  assert.equal(nodes['settings-persona-neutral'].disabled, true);
  document.handlers.keydown({key:'Escape', preventDefault(){}});
  assert.equal(nodes['settings-dialog'].hidden, true, 'pending persona load must not prevent closing');
  independent.personaChanged('neutral');
  finishLoad('gentleman'); await independentOpen; await Promise.resolve();
  assert.equal(nodes['settings-persona-neutral'].checked, true, 'push wins over stale get');
  const rejected = window.Settings.create({invoke: name => name === 'persona_get'
    ? Promise.reject('offline') : Promise.resolve({widget: false, autostart: {state: 'disabled'}})});
  await rejected.open(); await Promise.resolve();
  assert.equal(nodes['settings-persona-error'].textContent, 'No se pudo cargar la personalidad.');
  assert.equal(nodes['settings-persona-neutral'].disabled, true);
  nodes['settings-close'].handlers.click();
  let resolveSave;
  const race = window.Settings.create({invoke: name => name === 'settings_get'
    ? Promise.resolve({widget: false, autostart: {state: 'disabled'}})
    : name === 'persona_get' ? Promise.resolve('gentleman') : new Promise(resolve => { resolveSave = resolve; })});
  await race.open(); await Promise.resolve();
  nodes['settings-persona-neutral'].checked = true;
  const raceSave = nodes['settings-persona-neutral'].handlers.change();
  race.personaChanged('gentleman'); resolveSave('neutral'); await raceSave;
  assert.equal(nodes['settings-persona-gentleman'].checked, true, 'push wins over stale set');
  nodes['settings-close'].handlers.click();
  const loads = [];
  const deviceModal = window.Settings.create({invoke: name => {
    if (name === 'settings_get') return Promise.resolve({widget: false, autostart: {state: 'disabled'}});
    if (name === 'persona_get') return Promise.resolve('gentleman');
    if (name === 'voice_devices') return new Promise(resolve => loads.push(resolve));
    return Promise.reject('save failed');
  }});
  await deviceModal.open();
  const refreshOld = nodes['settings-refresh-devices'].handlers.click();
  const refreshNew = nodes['settings-refresh-devices'].handlers.click();
  const payload = {inputs:['Mic'], outputs:['Speaker'], input:'Mic', output:null, missing_notice:'notice', input_error:null, output_error:'output failed'};
  loads[2](payload); await refreshNew;
  assert.equal(nodes['settings-status'].textContent, 'Altavoz: output failed');
  assert.equal(nodes['settings-input'].value, 'Mic');
  loads[1]({...payload, inputs:['stale'], input:'stale'}); await refreshOld;
  loads[0]({...payload, inputs:['older'], input:'older'}); await Promise.resolve();
  assert.equal(nodes['settings-input'].value, 'Mic', 'stale loads must not overwrite latest refresh');
  nodes['settings-input'].value = 'default';
  await nodes['settings-input'].handlers.change();
  assert.equal(nodes['settings-input'].value, 'Mic');
  assert.equal(nodes['settings-status'].textContent, 'save failed');
  const inputFailure = nodes['settings-refresh-devices'].handlers.click();
  loads[3]({...payload, inputs: [], input: null, input_error: 'input failed', output_error: null}); await inputFailure;
  assert.equal(nodes['settings-status'].textContent, 'Micrófono: input failed');
  nodes['settings-output'].value = 'Speaker';
  await nodes['settings-output'].handlers.change();
  assert.equal(nodes['settings-output'].value, 'default', 'other selector remains usable and reverts on save failure');
  assert.equal(nodes['settings-status'].textContent, 'save failed');
  const malformed = nodes['settings-refresh-devices'].handlers.click(); loads[4]({inputs: 'bad'}); await malformed;
  assert.equal(nodes['settings-status'].textContent, 'No se pudieron cargar los dispositivos de audio.');
  assert.equal(nodes['settings-input'].disabled, true);
  nodes['settings-close'].handlers.click();
  const mobileCalls = [];
  let mobileDevices = {inputs: ['Predeterminado'], outputs: ['Predeterminado'], input: null, output: 'old device', input_error: null, output_error: null, missing_notice: 'fallback notice'};
  const mobile = window.Settings.create({invoke: async (name, args) => {
    mobileCalls.push([name, args]);
    if (name === 'settings_get') return {platform: 'mobile', widget: false, voice: false, autostart: {error: 'not available'}};
    if (name === 'persona_get') return 'gentleman';
    if (name === 'voice_devices') return mobileDevices;
  }});
  await mobile.open();
  await Promise.resolve();
  for (const kind of ['input', 'output']) {
    assert.deepEqual(nodes[`settings-${kind}`].children.map(option => [option.value, option.textContent]), [['default', 'Predeterminado']]);
    assert.equal(nodes[`settings-${kind}`].value, 'default');
    await nodes[`settings-${kind}`].handlers.change();
    assert.equal(mobileCalls.find(([name]) => name === `settings_set_voice_${kind}`)[1].name, null);
  }
  assert.equal(nodes['settings-status'].textContent, '');
  mobileDevices = {inputs: [], outputs: [], input: null, output: null, input_error: null, output_error: null, missing_notice: ''};
  await nodes['settings-refresh-devices'].handlers.click();
  for (const kind of ['input', 'output']) assert.deepEqual(nodes[`settings-${kind}`].children.map(option => [option.value, option.textContent]), [['default', 'Predeterminado']]);
  assert.equal(nodes['settings-widget'].disabled, true);
  assert.equal(nodes['settings-autostart'].disabled, true);
  assert.equal(nodes['settings-widget-row'].hidden, true);
  assert.equal(nodes['settings-autostart-row'].hidden, true);
  assert.equal(nodes['settings-core-alternative'].disabled, false);
  nodes['settings-core-alternative'].value = '100.64.0.1:7443';
  await nodes['settings-core-alternative-save'].handlers.click();
  assert.equal(mobileCalls.find(([name]) => name === 'settings_set_core_alternative')[1].address, '100.64.0.1:7443');
  await nodes['settings-widget'].handlers.change();
  await nodes['settings-autostart'].handlers.change();
  assert(!mobileCalls.some(([name]) => name === 'settings_set_widget' || name === 'settings_set_autostart'));
  console.log('settings modal structure, toggles, persona, error and focus passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
