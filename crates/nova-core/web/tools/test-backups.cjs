const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
async function load(file = 'backups.js') {
  const source = fs.readFileSync(path.join(__dirname, '..', file), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}
const data = (extra = {}) => ({ configured: false, running: false, lastOk: null, lastFailure: null, items: [], ...extra });
async function setup(initial = data()) {
  const { createBackups } = await load();
  let view, id = 0, expired = 0, response = { status: 200 }, get = { status: 200, data: initial };
  const states = [], calls = [], timers = new Map();
  const answer = async value => { value = await value; if (value instanceof Error) throw value; return value; };
  const flow = createBackups({ api: {
    backups: () => answer(get),
    backupPassphrase: (...args) => { calls.push(['passphrase', ...args]); return answer(response); },
    backupRun: (...args) => { calls.push(['run', ...args]); return answer(response); },
    backupDelete: (...args) => { calls.push(['delete', ...args]); return answer(response); }
  }, render: state => { view = state; states.push(JSON.stringify(state)); }, expire: () => expired++, csrf: () => 'token',
  setTimer: (fn, delay) => { timers.set(++id, { fn, delay }); return id; }, clearTimer: key => timers.delete(key) });
  await flow.open();
  return { flow, calls, timers, states, view: () => view, expired: () => expired,
    response: value => { response = value; }, get: value => { get = value; },
    tick: async () => { const [key, timer] = timers.entries().next().value; timers.delete(key); assert.equal(timer.delay, 2000); await timer.fn(); } };
}
const valid = { current: 'old secret password', next: 'new secret password', repeat: 'new secret password', saved: true, account: 'account secret password' };
test('validates in order without leaking passwords', async () => {
  const h = await setup(data({ configured: true }));
  for (const [input, text] of [
    [{ next: 'short', repeat: '', saved: false, current: '' }, 'La contraseña necesita al menos 12 caracteres.'],
    [{ next: 'x'.repeat(257), repeat: '', saved: false, current: '' }, 'La contraseña es demasiado larga.'],
    [{ ...valid, repeat: 'different', saved: false, current: '' }, 'Las contraseñas no coinciden.'],
    [{ ...valid, saved: false, current: '' }, 'Confirma que has guardado la contraseña fuera de Nova.'],
    [{ ...valid, current: '' }, 'Escribe la contraseña actual.']
  ]) { assert.equal(await h.flow.setPassphrase(input), true); assert.equal(h.view().error, text); }
  assert.equal(h.calls.length, 0);
  assert.ok(h.states.every(s => !s.includes('secret password') && !s.includes('different')));
});
test('activation and change reload and never render passwords', async () => {
  const h = await setup();
  assert.equal(await h.flow.setPassphrase(valid), true);
  assert.deepEqual(h.calls[0], ['passphrase', undefined, valid.next, 'token', valid.account]);
  assert.equal(h.view().message, 'Copias activadas.');
  h.get({ status: 200, data: data({ configured: true }) }); await h.flow.open();
  await h.flow.setPassphrase(valid);
  assert.deepEqual(h.calls[1], ['passphrase', valid.current, valid.next, 'token', undefined]);
  assert.equal(h.view().message, 'Contraseña cambiada.');
  assert.ok(h.states.every(s => !s.includes(valid.current) && !s.includes(valid.next)));
});
test('account validation, error messages and ambiguous activation reload', async () => {
  const h = await setup();
  await h.flow.setPassphrase({ ...valid, account: '', next: '' });
  assert.equal(h.view().error, 'Escribe tu contraseña de esta web.'); assert.equal(h.calls.length, 0);
  h.response({ status: 403, data: { error: 'wrong_account' } }); await h.flow.setPassphrase(valid);
  assert.equal(h.view().error, 'Tu contraseña de esta web no es correcta.');
  h.response({ status: 429, data: { error: 'wait', seconds: 17 } }); await h.flow.setPassphrase(valid);
  assert.equal(h.view().error, 'Demasiados intentos. Espera 17 segundos.');
  for (const response of [new Error('offline'), { status: 403, data: { error: 'wrong_passphrase' } }]) {
    h.get({ status: 200, data: data() }); await h.flow.open();
    h.get({ status: 200, data: data({ configured: true }) }); h.response(response);
    await h.flow.setPassphrase(valid); assert.equal(h.view().data.configured, true);
  }
  assert.ok(h.states.every(s => !s.includes(valid.account)));
});
test('open clears old success and read failures remain visible', async () => {
  const h = await setup(); await h.flow.setPassphrase(valid);
  h.get(new Error('offline')); await h.flow.open();
  assert.equal(h.view().message, null); assert.equal(h.view().error, 'No puedo hablar con Nova.');
});
test('api includes account only when supplied', async () => {
  const { createApi } = await load('api.js'); const bodies = [];
  const api = createApi(async (url, options) => { bodies.push(JSON.parse(options.body)); return { status: 200, json: async () => ({}) }; });
  await api.backupPassphrase(undefined, 'next', 'csrf', 'account');
  await api.backupPassphrase('current', 'next', 'csrf');
  assert.deepEqual(bodies, [{ new: 'next', account: 'account' }, { current: 'current', new: 'next' }]);
});
test('error codes and network failures', async () => {
  const h = await setup();
  for (const [code, text] of Object.entries({ invalid: 'Revisa los datos.', wrong_passphrase: 'La contraseña actual no es correcta.', not_configured: 'Primero activa las copias con una contraseña.', busy: 'Ya hay una copia en marcha.', not_found: 'Esa copia ya no existe.', last_copy: 'No se puede borrar la única copia.', unknown: 'No he podido hacerlo. Vuelve a intentarlo.' })) {
    h.response({ status: 400, data: { error: code } }); await h.flow.run(); assert.equal(h.view().error, text);
  }
  h.response(new Error('offline')); await h.flow.run(); assert.equal(h.view().error, 'No puedo hablar con Nova.');
});
test('polling, 202, stop and late answers', async () => {
  const h = await setup(data({ running: true })); assert.equal(h.timers.size, 1);
  h.get({ status: 200, data: data() }); await h.tick(); assert.equal(h.timers.size, 0);
  h.response({ status: 202 }); await h.flow.run(); assert.equal(h.timers.size, 1);
  let resolve; h.get(new Promise(r => { resolve = r; })); const pending = h.tick();
  h.flow.stop(); const count = h.states.length; resolve({ status: 200, data: data({ running: true }) }); await pending;
  assert.equal(h.states.length, count); assert.equal(h.timers.size, 0);
});
test('busy blocks double clicks and deletion requires confirmation', async () => {
  const h = await setup(); let resolve;
  h.response(new Promise(r => { resolve = r; }));
  const pending = h.flow.run(); await h.flow.run(); h.flow.askDelete('one');
  assert.equal(h.calls.length, 1); assert.equal(h.view().confirming, null);
  resolve({ status: 202 }); await pending;
  h.flow.askDelete('one'); assert.equal(h.view().confirming, 'one'); h.flow.cancelDelete();
  await h.flow.confirmDelete(); assert.equal(h.calls.length, 1);
  h.flow.askDelete('two'); h.response({ status: 200 }); await h.flow.confirmDelete();
  assert.deepEqual(h.calls[1], ['delete', 'two', 'token']); assert.equal(h.view().confirming, null);
});
test('401 expires for reads and actions', async () => {
  const h = await setup(); h.get({ status: 401 }); await h.flow.open(); assert.equal(h.expired(), 1);
  h.response({ status: 401 }); await h.flow.run(); assert.equal(h.expired(), 2);
});
test('labels use browser calendar days, sizes and encoded URLs', async () => {
  const { describe, itemLabel, size, downloadHref } = await load();
  const now = new Date(2025, 0, 2, 0, 30).getTime();
  const item = { at: new Date(2025, 0, 2, 0, 0).getTime() / 1000, bytes: 38 * 1024 * 1024, automatic: true };
  assert.deepEqual(itemLabel(item, now), { when: 'hoy a las 00:00', size: '38 MB', kind: 'Automática' });
  assert.equal(describe(data({ lastOk: item, lastFailure: { message: 'error' } }), now).last, 'Última copia: hoy a las 00:00 · 38 MB');
  assert.equal(describe(data({ lastFailure: { message: 'error' } }), now).failure, 'La última copia falló: error');
  assert.equal(describe(data(), now).last, 'Todavía no hay copias.');
  assert.equal(itemLabel({ ...item, at: new Date(2025, 0, 1, 23, 59).getTime() / 1000, automatic: false }, now).when, 'ayer a las 23:59');
  assert.equal(itemLabel({ ...item, at: new Date(2024, 11, 28, 13, 0).getTime() / 1000 }, now).when, '28 de diciembre a las 13:00');
  assert.equal(size(1536), '1,5 KB'); assert.equal(size(1024 ** 3), '1 GB');
  assert.equal(downloadHref('a &?.novabackup'), '/api/backups/download?file=a%20%26%3F.novabackup');
});
test('backup API sends expected paths, bodies and CSRF', async () => {
  const { createApi } = await load('api.js'); const requests = [];
  const api = createApi(async (url, options) => { requests.push({ url, options }); return { status: 200, json: async () => ({}) }; });
  await api.backups(); await api.backupPassphrase(undefined, 'next', 't'); await api.backupPassphrase('old', 'next', 't'); await api.backupRun('t'); await api.backupDelete('file', 't');
  assert.deepEqual(requests.map(r => r.url), ['/api/backups', '/api/backups/passphrase', '/api/backups/passphrase', '/api/backups/run', '/api/backups/delete']);
  assert.deepEqual(requests.slice(1).map(r => JSON.parse(r.options.body)), [{ new: 'next' }, { current: 'old', new: 'next' }, {}, { file: 'file' }]);
  assert.ok(requests.slice(1).every(r => r.options.headers['X-Nova-CSRF'] === 't'));
});
