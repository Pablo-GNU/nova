const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
async function load(name) {
  const source = fs.readFileSync(path.join(__dirname, '..', name), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}
test('balloon is a closed stepped outline with an optional tail', async () => {
  const { balloonPath } = await load('balloon.js');
  const withTail = balloonPath(300, 100, true);
  assert.match(withTail, /^M /);
  assert.match(withTail, / Z$/);
  assert.notEqual(withTail, balloonPath(300, 100, false));
  assert.doesNotMatch(withTail, /NaN|Infinity/);
});
test('polling pauses, recovers, follows jobs and expires on 401', async () => {
  const { createPoller } = await load('polling.js');
  let hidden = false, route = 'inicio', response = { status: 200, data: {} }, timer, delay;
  let expired = 0, offline = 0, rendered = 0, requests = 0;
  const poller = createPoller({ request: async () => {
    requests++;
    if (response instanceof Error) throw response;
    return response;
  }, route: () => route, hidden: () => hidden,
  render: () => rendered++, offline: () => offline++, expire: () => expired++,
  setTimer: (fn, ms) => { timer = fn; delay = ms; return 1; }, clearTimer: () => { timer = null; } });
  await poller.refresh(); assert.equal(delay, 10000); assert.equal(rendered, 1);
  hidden = true; poller.pause(); assert.equal(timer, null);
  await poller.refresh(); assert.equal(rendered, 1); assert.equal(requests, 1);
  hidden = false; response = Error('offline'); await poller.refresh(); assert.equal(offline, 1);
  response = { status: 200, data: { job: { state: 'running' } } }; route = 'cerebro';
  await poller.refresh(); assert.equal(delay, 1000); assert.equal(rendered, 2);
  response = { status: 200, data: { job: { state: 'done' } } }; await timer();
  assert.equal(delay, 10000);
  response = { status: 401 }; await timer(); assert.equal(expired, 1); assert.equal(timer, null);
  assert.equal(requests, 5);
});
test('job conflicts distinguish busy and turn', async () => {
  const { jobConflict } = await load('brain.js');
  assert.equal(jobConflict('busy').title, 'Estoy trabajando…');
  assert.equal(jobConflict('turn').detail, 'Hay una conversación en curso. Espera a que termine.');
});
test('idle actions and initial hidden views are present', () => {
  const app = fs.readFileSync(path.join(__dirname, '..', 'app.js'), 'utf8');
  const html = fs.readFileSync(path.join(__dirname, '..', 'index.html'), 'utf8');
  for (const text of ['Actualizar Nova', 'Pone al día el motor del cerebro.',
    'Actualizar extensiones', 'Pone al día los complementos.', 'Más opciones',
    'Cambiar a una versión nueva', 'Instala la próxima versión completa del cerebro. Tarda más.']) {
    assert.ok(app.includes(text), text);
  }
  assert.match(html, /<main class="frame" hidden>/);
  assert.match(html, /<main id="scene" class="scene" hidden>/);
  assert.match(html, /id="loading"[^>]*hidden>Cargando…/);
});
test('Escape closes the menu and restores focus', async () => {
  const { closeMenuOnEscape } = await load('menu.js');
  let focused = 0;
  const menu = { hidden: false };
  const trigger = { focus() { focused++; }, setAttribute(name, value) { this[name] = value; } };
  closeMenuOnEscape({ key: 'Escape' }, menu, trigger, [trigger]);
  assert.equal(menu.hidden, true); assert.equal(focused, 1); assert.equal(trigger['aria-expanded'], 'false');
});
