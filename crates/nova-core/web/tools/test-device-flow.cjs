const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
async function load() {
  const source = fs.readFileSync(path.join(__dirname, '..', 'devices.js'), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}
test('PWA code lifecycle clears secrets, expires and cancels', async () => {
  const { createDevices } = await load();
  let clock = 0;
  let tick;
  let available = null;
  let devices = [];
  let view;
  let cancelled = 0;
  const api = {
    devices: async () => ({ status: 200, data: { devices, pwa: available } }),
    pwaCode: async () => ({ status: 200, data: { code: 'ABCDE-FGHJK', expires_in: 600,
      origin: 'https://nova.example:443' } }),
    pwaCancel: async () => { cancelled++; return { status: 204 }; }
  };
  const flow = createDevices({ api, render: value => { view = value; },
    now: () => new Date(clock), setTimer: callback => { tick = callback; return 1; },
    clearTimer: () => {}, csrf: () => 'token' });
  await flow.start();
  assert.equal(view.pwa, null);
  available = { origin: 'https://nova.example:443', code_expires_in: null };
  await flow.start();
  assert.ok(view.pwa);
  await flow.beginPwa();
  assert.equal(view.pwaCode, 'ABCDE-FGHJK');
  devices = [{ id: 'phone', name: 'iPhone', revoked: false }];
  await flow.start();
  assert.equal(view.pwaNotice, 'Dispositivo vinculado: iPhone.');
  clock = 19000; tick();
  assert.equal(view.pwaCountdown, '9:41');
  clock = 600000; tick();
  assert.equal(view.pwaCode, null);
  assert.equal(view.pwaExpired, true);
  await flow.beginPwa();
  await flow.cancelPwa();
  assert.equal(cancelled, 1);
  assert.equal(view.pwaCode, null);
  await flow.beginPwa();
  flow.closePwa();
  assert.equal(view.pwaCode, null);
});

test('PWA polls preserve offline code, detect ended codes and allow cancellation', async () => {
  const { createDevices } = await load();
  for (const added of [false, true]) {
    let tick, view, response = { status: 200, data: { devices: [], pwa: { code_expires_in: 30 } } };
    let resolve, cancels = 0, cleared = 0;
    const api = { devices: () => typeof response === 'function' ? response() : Promise.resolve(response),
      pwaCode: async () => ({ status: 200, data: { code: 'CODE', expires_in: 600 } }),
      pwaCancel: async () => { cancels++; return { status: 204 }; } };
    const flow = createDevices({ api, render: v => { view = v; }, setTimer: f => { tick = f; return 1; },
      clearTimer: () => { cleared++; } });
    const poll = async () => { for (let i = 0; i < 10; i++) tick(); for (let i = 0; i < 5; i++) await Promise.resolve(); };
    await flow.start(); await flow.beginPwa();
    response = () => Promise.reject(Error('offline')); await poll();
    assert.equal(view.state, 'pwa-code'); assert.equal(view.pwaCode, 'CODE'); assert.equal(view.pwaOffline, true);
    response = { status: 200, data: { devices: added ? [{ id: '1', name: 'iPhone' }] : [], pwa: { code_expires_in: null } } };
    await poll(); assert.equal(view.pwaCode, null); assert.equal(view.pwaGone, !added);
    if (added) assert.equal(view.pwaNotice, 'Dispositivo vinculado: iPhone.');
    assert.ok(cleared); await flow.beginPwa();
    response = () => new Promise(r => { resolve = r; }); await poll(); await flow.cancelPwa();
    assert.equal(cancels, 1); assert.equal(view.state, 'list');
    resolve({ status: 200, data: { devices: [], pwa: null } }); await Promise.resolve(); await Promise.resolve();
    assert.equal(view.state, 'list');
  }
});
test('closing PWA does not reset unrelated device flows', async () => {
  const { createDevices } = await load();
  let view;
  const flow = createDevices({ api: { devices: async () => ({ status: 200,
    data: { devices: [{ id: '1', name: 'PC' }] } }) }, render: value => { view = value; } });
  await flow.start(); flow.remove('1'); flow.closePwa();
  assert.equal(view.state, 'confirm-remove');
  flow.back(); flow.beginPair(); flow.closePwa();
  assert.equal(view.state, 'pair-address');
});
test('device flow: list, removal, pairing and single-flight requests', async () => {
  const { createDevices } = await load();
  const calls = [];
  let resolve;
  const devices = [{ id: '1', name: 'PC', online: true }];
  const api = {
    devices: async () => ({ status: 200, data: { devices } }),
    removeDevice: async (...args) => { calls.push(['remove', ...args]); return { status: 204 }; },
    pair: (...args) => { calls.push(['pair', ...args]); return new Promise(r => { resolve = r; }); },
    pairConfirm: async (...args) => { calls.push(['confirm', ...args]); return { status: 200 }; },
    pairCancel: async (...args) => { calls.push(['cancel', ...args]); return { status: 204 }; }
  };
  const views = [];
  const flow = createDevices({ api, render: view => views.push(view), csrf: () => 'token' });
  await flow.start();
  assert.equal(views.at(-1).state, 'list');
  flow.remove('1'); assert.equal(views.at(-1).state, 'confirm-remove');
  flow.back(); assert.equal(views.at(-1).state, 'list');
  flow.remove('1'); await flow.confirmRemove();
  assert.deepEqual(calls.shift(), ['remove', '1', 'PC', 'token']);
  assert.equal(views.at(-1).state, 'list');
  flow.beginPair(); assert.equal(views.at(-1).state, 'pair-address');
  const pending = flow.pair('192.0.2.50:7000');
  assert.equal(views.at(-1).state, 'pair-sending');
  await flow.pair('another'); assert.equal(calls.length, 1);
  resolve({ status: 202, data: { request: 'r', name: 'Placa', kind: 'terminal', fingerprint: '12345678' } });
  await pending; assert.equal(views.at(-1).state, 'pair-fingerprint');
  assert.equal(views.at(-1).pair.fingerprint, '12345678');
  await flow.confirmPair(); assert.equal(views.at(-1).state, 'pair-done');
  assert.deepEqual(calls.at(-1), ['confirm', 'r', 'token']);
  await flow.start(); flow.beginPair();
  const second = flow.pair('192.0.2.50:7000');
  resolve({ status: 202, data: { request: 'r2', fingerprint: '1234' } });
  await second; await flow.cancelPair();
  assert.deepEqual(calls.at(-1), ['cancel', 'r2', 'token']);
  assert.equal(views.at(-1).state, 'list');
});
test('device flow: errors, retry and session expiry', async () => {
  const { createDevices } = await load();
  let response = { status: 200, data: { devices: [{ id: '1', name: 'PC' }] } };
  let expired = 0;
  const api = { devices: async () => response, removeDevice: async () => response,
    pair: async () => response, pairConfirm: async () => response, pairCancel: async () => response };
  let view;
  const flow = createDevices({ api, render: value => { view = value; }, expire: () => expired++ });
  await flow.start(); flow.remove('1');
  response = { status: 409, data: { error: 'children' } }; await flow.confirmRemove();
  assert.equal(view.message.detail, 'Primero quita los equipos que dependen de este.');
  await flow.start(); // failure on list can be retried
  assert.equal(view.state, 'error');
  response = { status: 200, data: { devices: [] } }; await flow.retry();
  flow.beginPair();
  for (const [error, text] of [['unreachable', 'No puedo conectar con ese equipo.'],
    ['invalid', 'La dirección no es válida.'], ['already', 'Ese equipo ya está vinculado.']]) {
    response = { status: 422, data: { error } }; await flow.pair('x');
    assert.equal(view.message.detail, text); assert.equal(view.state, 'pair-address');
  }
  response = { status: 202, data: { request: 'r', fingerprint: '1234' } };
  await flow.pair('x'); response = { status: 409, data: { error: 'expired' } };
  await flow.confirmPair(); assert.equal(view.message.detail, 'La solicitud ha caducado.');
  response = { status: 200, data: { devices: [] } }; await flow.retry(); flow.beginPair();
  response = { status: 202, data: { request: 'r', fingerprint: '1234' } }; await flow.pair('x');
  response = { status: 409, data: { error: 'busy' } }; await flow.confirmPair();
  assert.equal(view.state, 'error');
  assert.equal(view.message.title, 'Ahora no puedo vincularlo.');
  assert.equal(view.message.detail,
    'Hay otra vinculación en marcha con ese equipo. Prueba en un momento.');
  response = { status: 200, data: { devices: [] } }; await flow.retry();
  response = { status: 401 }; await flow.start(); assert.equal(expired, 1);
  api.devices = async () => { throw Error('offline'); };
  await flow.start(); assert.equal(view.state, 'error');
  assert.equal(view.message.title, 'No puedo hablar con Nova.');
});
test('confirmation explains a device role mismatch', async () => {
  const { createDevices } = await load();
  let view;
  const flow = createDevices({ api: {
    devices: async () => ({ status: 200, data: { devices: [] } }),
    pair: async () => ({ status: 202, data: { request: 'r', fingerprint: '1234' } }),
    pairConfirm: async () => ({ status: 422, data: { error: 'invalid' } })
  }, render: value => { view = value; } });
  await flow.start(); flow.beginPair(); await flow.pair('x'); await flow.confirmPair();
  assert.equal(view.state, 'error');
  assert.equal(view.message.title, 'Ese equipo no se puede vincular así.');
  assert.equal(view.message.detail,
    'No es del tipo que esperaba. Reinicia su vinculación y prueba otra vez.');
});
test('confirmation explains unreachable device and unavailable core', async () => {
  const { createDevices } = await load();
  let response;
  let view;
  const flow = createDevices({ api: {
    devices: async () => ({ status: 200, data: { devices: [] } }),
    pair: async () => ({ status: 202, data: { request: 'r', fingerprint: '1234' } }),
    pairConfirm: async () => response
  }, render: value => { view = value; } });
  await flow.start(); flow.beginPair(); await flow.pair('x');
  response = { status: 422, data: { error: 'unreachable' } };
  await flow.confirmPair();
  assert.equal(view.message.detail, 'No puedo conectar con ese equipo.');
  await flow.retry(); flow.beginPair(); await flow.pair('x');
  response = { status: 503, data: { error: 'unavailable' } };
  await flow.confirmPair();
  assert.equal(view.message.title, 'No puedo hablar con Nova.');
});

test('pairing requires a non-empty fingerprint', async () => {
  const { createDevices } = await load();
  let view, confirms = 0;
  let fingerprint;
  const flow = createDevices({ api: {
    devices: async () => ({ status: 200, data: { devices: [] } }),
    pair: async () => ({ status: 202, data: { request: 'r', fingerprint } }),
    pairConfirm: async () => { confirms++; return { status: 200 }; }
  }, render: value => { view = value; } });
  await flow.start();
  flow.beginPair();
  for (const value of [undefined, '', '  ']) {
    fingerprint = value;
    await flow.pair('address');
    assert.notEqual(view.state, 'pair-fingerprint');
    await flow.confirmPair();
    assert.equal(confirms, 0);
    if (view.state === 'error') await flow.retry();
    if (view.state === 'list') flow.beginPair();
  }
});
test('removal and confirmation errors are explained', async () => {
  const { createDevices } = await load();
  let response;
  let view;
  const api = {
    devices: async () => ({ status: 200, data: { devices: [{ id: '1', name: 'PC' }] } }),
    removeDevice: async () => response, pair: async () => ({ status: 202,
      data: { request: 'r', fingerprint: '1234' } }), pairConfirm: async () => response
  };
  const flow = createDevices({ api, render: value => { view = value; } });
  await flow.start(); flow.remove('1'); response = { status: 404 };
  await flow.confirmRemove(); assert.equal(view.message.detail, 'Ese equipo ya no está aquí.');
  flow.back(); flow.beginPair(); await flow.pair('x');
  response = { status: 409, data: { error: 'changed' } }; await flow.confirmPair();
  assert.equal(view.message.title, 'Ese no es el mismo equipo.');
  assert.equal(view.message.detail, 'La huella ha cambiado y no lo he registrado. ' +
    'Si ese equipo dice que está vinculado, reinicia su vinculación.');
  await flow.retry(); assert.equal(view.state, 'list');
});
