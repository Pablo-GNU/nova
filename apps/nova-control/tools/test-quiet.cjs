const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');

function setup(initial) {
  let value = initial;
  global.localStorage = {
    getItem: () => value,
    setItem: (key, next) => { value = next; },
  };
  delete require.cache[require.resolve('../dist/quiet.js')];
  return {api: require('../dist/quiet.js'), stored: () => value};
}

function snapshot() {
  return {
    version: 1,
    tz: 'Europe/Madrid',
    schedules: [
      {id: 'pc', name: 'PC', days: [1, 3, 5], start: '00:00', end: '07:30',
        devices: [{kind: 'desktop'}], enabled: true},
      {id: 'terminal', name: 'Terminal', days: [6, 7], start: '00:30', end: '05:00',
        devices: [{kind: 'terminal'}], enabled: true},
    ],
    manual: [],
    skips: [],
    state: {active: false, source: null, schedule_name: null, until_ms: null},
    revision: 1,
  };
}

test('app forwards quiet events and connection changes', () => {
  const app = fs.readFileSync(path.join(__dirname, '../dist/app.js'), 'utf8');
  assert.match(app, /listen\('quiet-changed', event => quietChanged\(event\.payload\.snapshot\)\)/);
  assert.match(app, /if \(!online\) quietOffline\(\)/);
  assert.match(app, /invoke\('quiet_get'\)/);
  const start = app.indexOf('let online = false;');
  const end = app.indexOf('const turns = new Map()', start);
  const calls = [];
  const context = {window: {Quiet: {load: () => null, apply: (...args) => calls.push(args)}}};
  vm.runInNewContext(app.slice(start, end) + `
    quietKind = 'phone';
    quietChanged({state: {active: true}});
    quietOffline();
  `, context);
  assert.equal(calls.length, 2);
  assert.equal(calls[0][0].state.active, true);
  assert.equal(calls[0][1].connected, true);
  assert.equal(calls[0][1].kind, 'phone');
  assert.equal(calls[1][0], calls[0][0]);
  assert.equal(calls[1][1].connected, false);
});

const pc = {connected: false, deviceId: 'pc', kind: 'desktop'};
const terminal = {connected: false, deviceId: 'board', kind: 'terminal'};
const time = value => Date.parse(value + '+01:00');

test('offline schedules respect days, targets, borders and midnight', () => {
  const {api} = setup();
  const s = snapshot();
  api.apply(s, pc);
  for (const day of ['2026-01-05', '2026-01-07', '2026-01-09']) {
    assert.equal(api.isQuiet(time(day + 'T00:00:00')), true);
    assert.equal(api.isQuiet(time(day + 'T07:29:59')), true);
    assert.equal(api.isQuiet(time(day + 'T07:30:00')), false);
  }
  assert.equal(api.isQuiet(time('2026-01-06T00:00:00')), false);
  api.apply(s, terminal);
  for (const day of ['2026-01-10', '2026-01-11']) {
    assert.equal(api.isQuiet(time(day + 'T00:00:00')), false);
    assert.equal(api.isQuiet(time(day + 'T00:29:59')), false);
    assert.equal(api.isQuiet(time(day + 'T00:30:00')), true);
    assert.equal(api.isQuiet(time(day + 'T04:59:59')), true);
    assert.equal(api.isQuiet(time(day + 'T05:00:00')), false);
  }
  s.schedules[0] = {...s.schedules[0], days: [1], start: '23:00', end: '01:00'};
  api.apply(s, pc);
  assert.equal(api.isQuiet(time('2026-01-05T22:59:59')), false);
  assert.equal(api.isQuiet(time('2026-01-05T23:00:00')), true);
  assert.equal(api.isQuiet(time('2026-01-06T00:00:00')), true);
  assert.equal(api.isQuiet(time('2026-01-06T01:00:00')), false);
});

test('manual precedence, skips, connected state and descriptions', () => {
  const {api} = setup();
  const s = snapshot();
  const monday = time('2026-01-05T06:00:00');
  s.manual = [{target: 'all', on: true}, {target: {device: 'pc'}, on: false}];
  api.apply(s, pc);
  assert.equal(api.isQuiet(monday), true);
  assert.equal(api.describe(monday), 'No molestar hasta las 07:30');
  s.skips = [{schedule_id: 'pc', target: {kind: 'desktop'}, until_ms: monday + 1}];
  api.apply(s, pc);
  assert.equal(api.isQuiet(monday), false);
  assert.equal(api.describe(monday), '');
  assert.equal(api.isQuiet(monday + 1), true);
  s.manual.push({target: {kind: 'desktop'}, on: true});
  api.apply(s, pc);
  assert.equal(api.describe(monday), 'No molestar activado a mano');
  s.state = {active: true, source: 'manual', schedule_name: null, until_ms: null};
  api.apply(s, {...pc, connected: true});
  assert.equal(api.describe(monday), 'No molestar activado a mano');
  s.state = {active: true, source: null, schedule_name: null, until_ms: null};
  api.apply(s, {...pc, connected: true});
  assert.equal(api.describe(monday), 'No molestar');
  s.state.active = false;
  api.apply(s, {...pc, connected: true});
  assert.equal(api.isQuiet(monday), false);
});

test('pure evaluation distinguishes device kinds without changing current device', () => {
  const {api} = setup();
  const s = snapshot();
  const monday = time('2026-01-05T06:00:00');
  api.apply(s, terminal);
  assert.deepEqual(api.evaluate(s, 'desktop', monday), {source: 'schedule', end: '07:30'});
  assert.equal(api.evaluate(s, 'phone', monday), null);
  assert.equal(api.isQuiet(monday), false);
});

test('storage, corrupt cache and subscriptions', () => {
  const x = setup('{');
  assert.doesNotThrow(() => x.api.load());
  assert.equal(x.api.isQuiet(Date.now()), false);
  let calls = 0;
  const unsubscribe = x.api.subscribe(() => { calls++; });
  x.api.apply(snapshot(), pc);
  assert.equal(calls, 1);
  assert.deepEqual(JSON.parse(x.stored()), snapshot());
  unsubscribe();
  x.api.apply(snapshot(), pc);
  assert.equal(calls, 1);
  const y = setup(x.stored());
  y.api.load();
  y.api.apply(snapshot(), pc);
  assert.equal(y.api.isQuiet(time('2026-01-05T06:00:00')), true);
});
