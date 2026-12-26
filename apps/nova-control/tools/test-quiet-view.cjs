const {test} = require('node:test');
const assert = require('node:assert/strict');
const view = require('../dist/quiet-view.js');

const base = () => ({revision: 1, tz: 'Europe/Madrid', schedules: [], manual: [], skips: [],
  state: {active: false}});

test('helpers validate hours and targets', () => {
  assert.equal(view.parseTime('7:30'), '07:30');
  assert.equal(view.parseTime('24:00'), null);
  assert.equal(view.parseTime('7:3'), null);
  assert.deepEqual(view.validate({name: '', days: [], start: 'bad', end: 'bad', devices: []}), {
    name: 'Escribe un nombre', days: 'Elige al menos un día', start: 'Elige una hora válida',
    end: 'Elige una hora válida', devices: 'Elige al menos un dispositivo',
  });
  assert.equal(view.validate({name: 'x', days: [1], start: '7:30', end: '07:30',
    devices: ['all']}).end, 'La hora de fin debe ser distinta');
  assert.deepEqual(view.toggleTarget(['all'], {kind: 'phone'}), [{kind: 'phone'}]);
  assert.deepEqual(view.toggleTarget([{kind: 'phone'}], {kind: 'phone'}), [{kind: 'phone'}]);
  assert.deepEqual(view.toggleTarget([{kind: 'phone'}], 'all'), ['all']);
});

test('manual precedence and all transitions', () => {
  const s = base();
  s.manual = [{target: 'all', on: true}, {target: {kind: 'phone'}, on: false}];
  assert.deepEqual(view.manualFrom(s), {on: true, targets: [{kind: 'terminal'}, {kind: 'desktop'}]});
  s.manual = [{target: {kind: 'phone'}, on: true}, {target: 'all', on: false}];
  assert.equal(view.manualFrom(s).on, false);
  assert.deepEqual(view.manualChange({on: true, targets: ['all']},
    {on: true, targets: [{kind: 'phone'}]}), [
    {targets: ['all'], on: false}, {targets: [{kind: 'phone'}], on: true},
  ]);
  assert.deepEqual(view.manualChange({on: true, targets: [{kind: 'phone'}]},
    {on: true, targets: ['all']}), [{targets: ['all'], on: true}]);
});

test('manual helper preserves device targets and calculates moves', () => {
  const s = base();
  s.manual = [{target: {kind: 'desktop'}, on: true}, {target: {device: 'abc'}, on: true}];
  const before = view.manualFrom(s);
  assert.deepEqual(before, {on: true, targets: [{kind: 'desktop'}, {device: 'abc'}]});
  assert.deepEqual(view.manualChange(before, {on: true, targets: [{kind: 'phone'},
    {device: 'abc'}]}), [{targets: [{kind: 'desktop'}], on: false},
    {targets: [{kind: 'phone'}], on: true}]);
});

class Element {
  constructor(tag = 'div') {
    this.tagName = tag;
    this.children = [];
    this.handlers = {};
    this.textContent = '';
    this.value = '';
    this.disabled = false;
  }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(name, fn) { this.handlers[name] = fn; }
  setAttribute(name, value) { this[name] = value; }
  getAttribute(name) { return this[name] || null; }
  querySelectorAll(selector) {
    return selector === 'button' ? descendants(this).filter(node => node.tagName === 'button') : [];
  }
  focus() { if (this.doc) this.doc.activeElement = this; }
}
const tick = () => new Promise(setImmediate);
const descendants = node => [node, ...node.children.flatMap(descendants)];
const find = (root, predicate) => descendants(root).find(predicate);
const text = root => descendants(root).map(node => node.textContent).join(' ');
const click = node => { assert(node); node.handlers.click(); };
const findText = (root, value) => find(root, node => node.textContent === value);

test('view saves device targets, preserves form on push and rolls back failures', async () => {
  const names = ['list', 'form', 'status', 'name', 'start', 'end', 'back', 'title', 'days',
    'devices', 'save', 'delete', 'name-error', 'days-error', 'start-error', 'end-error',
    'devices-error'];
  const nodes = Object.fromEntries(names.map(name => [`quiet-${name}`, new Element()]));
  const root = nodes['quiet-list'];
  const form = nodes['quiet-form'];
  const doc = {getElementById: id => nodes[id], createElement: tag => new Element(tag)};
  const handlers = {};
  const snapshot = base();
  snapshot.schedules = [{id: 's', name: 'Antes', days: [1], start: '23:00', end: '07:30',
    devices: [{kind: 'phone'}, {device: 'voice-id'}], enabled: true}];
  const calls = [];
  let fail = false;
  const transport = {
    get: async () => snapshot,
    set: async (targets, on) => { calls.push({targets, on}); throw new Error('Fallo'); },
    save: async schedule => { calls.push(schedule); if (fail) throw new Error('Fallo');
      return {...snapshot, revision: 3, schedules: [schedule]}; },
    remove: async () => snapshot,
  };
  const mounted = await view.mount(doc, transport, async (name, fn) => { handlers[name] = fn; });
  await mounted.open();
  const toggle = find(root, node => node['aria-label'] === 'No molestar');
  click(toggle);
  await tick();
  assert.deepEqual(calls[0], {targets: ['all'], on: true});
  assert.equal(find(root, node => node['aria-label'] === 'No molestar')['aria-checked'], 'false');
  assert.match(nodes['quiet-status'].textContent, /Fallo/);
  click(findText(root, 'Editar'));
  const name = nodes['quiet-name'];
  name.value = 'Cambiado';
  name.handlers.input();
  handlers['quiet-changed']({payload: {snapshot: {...snapshot, revision: 2,
    schedules: [{...snapshot.schedules[0], name: 'Remoto'}]}}});
  assert.equal(nodes['quiet-name'], name);
  handlers['quiet-changed']({payload: {snapshot: {...snapshot, revision: 1}}});
  fail = true;
  form.handlers.submit({preventDefault() {}});
  await tick();
  assert.equal(nodes['quiet-name'].value, 'Cambiado');
  assert.match(nodes['quiet-status'].textContent, /Fallo/);
  assert.equal(nodes['quiet-save'].disabled, false);
  assert.deepEqual(calls.at(-1).devices, [{kind: 'phone'}, {device: 'voice-id'}]);
  click(nodes['quiet-back']);
  assert.match(text(root), /Remoto/);
  assert.doesNotMatch(text(root), /Antes/);
});

test('schedule chips are information and switch has a decorative track', async () => {
  const names = ['list', 'form', 'status', 'name', 'start', 'end', 'back', 'title', 'days',
    'devices', 'save', 'delete', 'name-error', 'days-error', 'start-error', 'end-error',
    'devices-error'];
  const nodes = Object.fromEntries(names.map(name => [`quiet-${name}`, new Element()]));
  const snapshot = base();
  snapshot.schedules = [{id: 's', name: 'Horario', days: [1], start: '00:00', end: '07:30',
    devices: ['all'], enabled: true}];
  const doc = {getElementById: id => nodes[id], createElement: tag => new Element(tag)};
  const mounted = await view.mount(doc, {get: async () => snapshot}, async () => {});
  await mounted.open();
  const root = nodes['quiet-list'];
  const toggle = find(root, node => node['aria-label'] === 'No molestar');
  assert(find(toggle, node => node.className === 'quiet-switch-track' && node['aria-hidden'] === 'true'));
  const monday = find(root, node => node['aria-label'] === 'lunes, sí');
  assert.equal(monday.tagName, 'span');
});

async function fixture(initial = base(), options = {}) {
  const names = ['list', 'form', 'status', 'name', 'start', 'end', 'back', 'title', 'days',
    'devices', 'save', 'delete', 'name-error', 'days-error', 'start-error', 'end-error',
    'devices-error'];
  const nodes = Object.fromEntries(names.map(name => [`quiet-${name}`, new Element()]));
  const handlers = {};
  const calls = [];
  let snapshot = structuredClone(initial);
  let failSet = 0;
  let failGet = '';
  let confirmCount = 0;
  const doc = {getElementById: id => nodes[id], createElement: tag => {
    const node = new Element(tag);
    node.doc = doc;
    return node;
  }};
  const transport = {
    get: async () => {
      calls.push(['get']);
      if (failGet) throw new Error(failGet);
      return structuredClone(snapshot);
    },
    set: async (targets, on) => {
      calls.push(['set', targets, on]);
      if (failSet && --failSet === 0) throw new Error('Error al mover');
      for (const target of targets) {
        if (target === 'all') snapshot.manual = [];
        snapshot.manual.push({target, on});
      }
      snapshot.revision++;
      return structuredClone(snapshot);
    },
    save: async schedule => {
      calls.push(['save', schedule]);
      snapshot.schedules = [schedule];
      snapshot.revision++;
      return structuredClone(snapshot);
    },
    remove: async id => { calls.push(['remove', id]); return snapshot; },
  };
  const mounted = await view.mount(doc, transport, async (name, fn) => { handlers[name] = fn; },
    {confirm: () => { confirmCount++; return false; }, ...options});
  return {nodes, doc, calls, handlers, mounted, root: nodes['quiet-list'],
    failOnSet: count => { failSet = count; }, failOnGet: message => { failGet = message; },
    confirmations: () => confirmCount};
}

test('manual view sends selected devices on and off', async () => {
  const f = await fixture();
  await f.mounted.open();
  click(findText(f.root, 'Placa'));
  click(findText(f.root, 'PC'));
  click(find(f.root, node => node['aria-label'] === 'No molestar'));
  await tick();
  assert.deepEqual(f.calls[1], ['set', [{kind: 'terminal'}, {kind: 'desktop'}], true]);
  click(find(f.root, node => node['aria-label'] === 'No molestar'));
  await tick();
  assert.deepEqual(f.calls[2], ['set', [{kind: 'terminal'}, {kind: 'desktop'}], false]);
});

test('manual move from all to phone sends ordered requests', async () => {
  const snapshot = base();
  snapshot.manual = [{target: 'all', on: true}];
  const f = await fixture(snapshot);
  await f.mounted.open();
  click(findText(f.root, 'iPhone'));
  await tick();
  assert.deepEqual(f.calls.slice(1), [['set', ['all'], false],
    ['set', [{kind: 'phone'}], true]]);
  assert.equal(find(f.root, node => node['aria-label'] === 'No molestar')['aria-checked'], 'true');
});

test('manual move recovers actual server snapshot when second request fails', async () => {
  const snapshot = base();
  snapshot.manual = [{target: 'all', on: true}];
  const f = await fixture(snapshot);
  await f.mounted.open();
  f.failOnSet(2);
  click(findText(f.root, 'iPhone'));
  await tick();
  assert.deepEqual(f.calls.slice(1), [['set', ['all'], false],
    ['set', [{kind: 'phone'}], true], ['get']]);
  assert.equal(find(f.root, node => node['aria-label'] === 'No molestar')['aria-checked'], 'false');
  assert.equal(f.nodes['quiet-status'].textContent, 'Error al mover');
});

test('disconnect and unsupported errors retain data and disable controls', async () => {
  const f = await fixture();
  await f.mounted.open();
  f.mounted.setConnected(false);
  assert.equal(f.nodes['quiet-status'].textContent, 'Sin conexión con Nova');
  assert.match(text(f.root), /Todavía no tienes horarios/);
  assert.equal(find(f.root, node => node['aria-label'] === 'No molestar').disabled, true);
  f.mounted.setConnected(true);
  f.failOnGet('quiet requires protocol minor 15');
  await f.mounted.open();
  assert.equal(f.nodes['quiet-status'].textContent, 'Tu Nova todavía no admite este modo.');
  assert.match(text(f.root), /Todavía no tienes horarios/);
});

test('refresh preserves focused control', async () => {
  const f = await fixture();
  await f.mounted.open();
  findText(f.root, 'PC').focus();
  f.handlers['quiet-changed']({payload: {snapshot: {...base(), revision: 2}}});
  assert.equal(f.doc.activeElement.textContent, 'PC');
  assert.equal(findText(f.root, 'PC'), f.doc.activeElement);
});

test('editor normalises hours and refused deletion has no effect', async () => {
  const snapshot = base();
  snapshot.schedules = [{id: 's', name: 'Horario', days: [1], start: '00:00', end: '07:30',
    devices: ['all'], enabled: true}];
  const f = await fixture(snapshot);
  await f.mounted.open();
  click(findText(f.root, 'Editar'));
  click(f.nodes['quiet-delete']);
  assert.equal(f.confirmations(), 1);
  assert.equal(f.calls.some(call => call[0] === 'remove'), false);
  f.nodes['quiet-start'].value = '7:30';
  f.nodes['quiet-start'].handlers.input();
  f.nodes['quiet-end'].value = '8:30';
  f.nodes['quiet-end'].handlers.input();
  f.nodes['quiet-form'].handlers.submit({preventDefault() {}});
  await tick();
  assert.equal(f.calls.at(-1)[1].start, '07:30');
  assert.equal(f.calls.at(-1)[1].end, '08:30');
});

test('client forwards exact command payloads', async () => {
  const calls = [];
  const client = view.client(async (...args) => { calls.push(args); });
  await client.get();
  await client.set([{kind: 'phone'}], true);
  await client.save({id: ''});
  await client.remove('a');
  assert.deepEqual(calls, [['quiet_get'], ['quiet_set', {targets: [{kind: 'phone'}], on: true}],
    ['quiet_schedule_save', {schedule: {id: ''}}], ['quiet_schedule_remove', {id: 'a'}]]);
});

test('now lines reuse per-kind evaluation and disclose specific targets', () => {
  const s = base();
  s.manual = [{target: {kind: 'phone'}, on: true}, {target: {device: 'abc'}, on: true}];
  const lines = view.nowLines(s, Date.parse('2026-01-05T05:00:00Z'));
  assert(lines.some(line => line.includes('iPhone · en silencio hasta que lo desactives')));
  assert(lines.some(line => line.includes('Algún dispositivo concreto tiene su propio ajuste')));
});
