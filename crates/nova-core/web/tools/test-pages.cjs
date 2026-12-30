const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
async function load(name) {
  const source = fs.readFileSync(path.join(__dirname, '..', name), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}
test('home priority and dates', async () => {
  const { homeMessage } = await load('home.js');
  const now = new Date(2026, 0, 5, 12, 0);
  const data = { started_at: new Date(2026, 0, 5, 9, 15).getTime() / 1000,
    brain: { state: 'ready', provider: true }, pending: 0 };
  assert.equal(homeMessage(data, now).title, 'Todo va bien.');
  assert.equal(homeMessage(data, now).detail, 'Llevo despierta desde las 09:15.');
  assert.match(homeMessage({ ...data, started_at: new Date(2026, 0, 4).getTime() / 1000 }, now).detail, /4 de enero/);
  assert.equal(homeMessage(null, now).title, 'No puedo hablar con Nova.');
  assert.equal(homeMessage({ ...data, brain: { state: 'down' }, pending: 1 }, now).title, 'El cerebro no responde.');
  assert.equal(homeMessage({ ...data, brain: { state: 'starting' }, pending: 1 }, now).title, 'Me estoy despertando…');
  assert.match(homeMessage({ ...data, pending: 2 }, now).detail, /Hay 2 permisos esperando/);
  assert.equal(homeMessage({ ...data, brain: { state: 'ready', provider: false } }, now).title, 'Me falta conectar un proveedor.');
});
test('provider status distinguishes unknown from disconnected', async () => {
  const { providerStatus } = await load('home.js');
  assert.equal(providerStatus(null), 'No se sabe');
  assert.equal(providerStatus(false), 'Proveedor no conectado');
  assert.equal(providerStatus(true), 'Proveedor conectado');
});
test('brain states and bounded output', async () => {
  const { brainMessage, jobLines, shouldPoll } = await load('brain.js');
  assert.equal(shouldPoll({ state: 'running' }), true);
  assert.equal(shouldPoll({ state: 'done' }), false);
  assert.equal(brainMessage({ state: 'failed' }).detail,
    'La versión anterior sigue ahí. Puedes ver el detalle abajo.');
  assert.match(brainMessage({ state: 'refused' }).detail, /Hay una conversación en curso/);
  assert.equal(jobLines({ lines: Array.from({ length: 205 }, (_, i) => String(i)) }).split('\n').length, 200);
});
test('router accepts known hashes and defaults to home', async () => {
  const { routeFor } = await load('router.js');
  assert.equal(routeFor('#cerebro'), 'cerebro');
  assert.equal(routeFor('#actividad'), 'actividad');
  assert.equal(routeFor('#copias'), 'copias');
  assert.equal(routeFor('#unknown'), 'inicio');
});
