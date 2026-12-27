const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
async function load() {
  const source = fs.readFileSync(path.join(__dirname, '..', 'activity.js'), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}
test('activity pagination, empty, retry and expiry', async () => {
  const { createActivity, actionName } = await load();
  let view, calls = [], expired = 0, reply = { status: 200, data: { items: [], more: false } };
  const api = { activity: async before => { calls.push(before); if (reply instanceof Error) throw reply;
    return reply; } };
  const flow = createActivity({ api, render: value => { view = value; }, expire: () => expired++ });
  await flow.start(); assert.equal(view.items.length, 0);
  assert.equal(view.message.title, 'Esto es lo que has hecho.');
  assert.equal(view.message.detail, 'Lo que se ha tocado desde esta web, y desde dónde.');
  reply = { status: 200, data: { items: [{ id: 'a' }], more: true } };
  await flow.start(); reply = { status: 200, data: { items: [{ id: 'b' }], more: false } };
  await flow.more(); assert.deepEqual(view.items.map(item => item.id), ['a', 'b']);
  assert.equal(calls.at(-1), 'a'); assert.equal(view.more, false);
  reply = Error('offline'); await flow.start(); assert.equal(view.state, 'error');
  assert.equal(view.message.title, 'No puedo hablar con Nova.');
  reply = { status: 401 }; await flow.retry(); assert.equal(expired, 1);
  assert.equal(actionName('login'), 'Entrada'); assert.equal(actionName('unknown'), 'Otra acción');
  assert.equal(actionName('restart'), 'Reinicio de Nova');
  assert.equal(actionName('brain_update'), 'Actualización del cerebro');
  assert.equal(actionName('brain_update_end'), 'Actualización del cerebro');
  const { resultName } = await load();
  assert.equal(resultName('brain_update_end', 'ok'), 'Terminada');
  assert.equal(resultName('brain_update_end', 'failed'), 'Fallida');
});
