const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
async function load() {
  const source = fs.readFileSync(path.join(__dirname, '..', 'devices.js'), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}
test('device summary and plain kinds', async () => {
  const { deviceMessage, deviceKind } = await load();
  assert.deepEqual(deviceMessage([]), { title: 'Todavía no hay equipos.',
    detail: 'Vincula el primero cuando quieras.' });
  assert.deepEqual(deviceMessage([{ name: 'Móvil', online: true },
    { name: 'Placa', online: false }]), { title: 'Tengo 1 equipo conectado.',
    detail: 'Falta por conectar: Placa.' });
  assert.equal(deviceKind('node'), 'Ordenador');
  assert.equal(deviceKind('control'), 'Móvil o app');
  assert.equal(deviceKind('terminal'), 'Placa');
});
test('revoked devices are excluded from the summary', async () => {
  const { deviceMessage } = await load();
  assert.deepEqual(deviceMessage([{ name: 'A', online: true },
    { name: 'B', online: true, revoked: true },
    { name: 'C', online: false, revoked: true }]), {
    title: 'Tengo 1 equipo conectado.', detail: 'Todos están aquí.'
  });
});
test('fingerprints and relative times use the supplied clock', async () => {
  const { fingerprintGroups, lastSeen } = await load();
  assert.equal(fingerprintGroups('123456789ABC'), '1234 5678 9ABC');
  const now = new Date(2026, 0, 5, 18, 15);
  assert.equal(lastSeen(null, now), 'Nunca');
  assert.equal(lastSeen((now.getTime() - 300000) / 1000, now), 'hace 5 minutos');
  assert.equal(lastSeen(new Date(2026, 0, 4, 18, 10).getTime() / 1000, now),
    'ayer a las 18:10');
});
