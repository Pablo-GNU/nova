const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
async function load() {
  const source = fs.readFileSync(path.join(__dirname, '..', 'providers.js'), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}
test('provider API sends only the documented fields with CSRF', async () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'api.js'), 'utf8');
  const { createApi } = await import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
  const calls = [];
  const api = createApi(async (url, options) => {
    calls.push({ url, options }); return { status: 204, json: async () => null };
  });
  await api.providers(); await api.providerLogin('a', 'oauth', undefined, 'csrf');
  await api.providerLogin('b', 'api_key', 'key', 'csrf');
  await api.providerAnswer('l', 'code', 'csrf'); await api.providerCancel('l', 'csrf');
  await api.providerLogout('a', 'csrf');
  assert.deepEqual(calls.map(call => call.url), ['/api/providers', '/api/providers/login',
    '/api/providers/login', '/api/providers/answer', '/api/providers/cancel', '/api/providers/logout']);
  assert.deepEqual(JSON.parse(calls[1].options.body), { provider: 'a', method: 'oauth' });
  assert.deepEqual(JSON.parse(calls[2].options.body), { provider: 'b', method: 'api_key', key: 'key' });
  assert.equal(calls[2].options.headers['X-Nova-CSRF'], 'csrf');
});
test('provider flow, key rejection, single flight and cancellation', async () => {
  const { createProviders, safeProviderUrl } = await load();
  let view, resolve, calls = [], login = null;
  const list = [{ id: 'a', name: 'A', oauth: true, api_key: true, connected: false }];
  const api = {
    providers: async () => ({ status: 200, data: { providers: list, login } }),
    providerLogin: (...args) => { calls.push(args); return new Promise(r => { resolve = r; }); },
    providerAnswer: async (...args) => { calls.push(args); return { status: 200 }; },
    providerCancel: async (...args) => { calls.push(args); login = null; return { status: 204 }; },
    providerLogout: async (...args) => { calls.push(args); return { status: 204 }; }
  };
  const flow = createProviders({ api, render: v => { view = v; }, csrf: () => 'csrf' });
  await flow.start(); assert.equal(view.state, 'list');
  flow.select('a'); assert.equal(view.state, 'method');
  await flow.connect('api_key', '!no'); assert.equal(view.message.detail, 'Esa clave no es válida.');
  assert.equal(calls.length, 0);
  const pending = flow.connect('api_key', 'secret');
  assert.equal(view.state, 'working'); assert.equal(JSON.stringify(view).includes('secret'), false);
  await flow.connect('api_key', 'other'); assert.equal(calls.length, 1);
  login = { id: 'l', provider: 'a', state: 'open', url: 'https://example.test/auth' };
  resolve({ status: 202 }); await pending;
  assert.equal(view.state, 'open'); assert.equal(view.url.host, 'example.test');
  assert.equal(safeProviderUrl('http://example.test'), null);
  assert.equal(safeProviderUrl('javascript:alert(1)'), null);
  login = { id: 'l', provider: 'a', state: 'code' }; await flow.refresh();
  assert.equal(view.state, 'code');
  login = { id: 'l', provider: 'a', state: 'done' }; await flow.answer('code');
  assert.equal(view.state, 'done'); assert.equal(view.message.title, 'Ya estoy conectado.');
  login = { id: 'l', provider: 'a', state: 'device', user_code: '1234' }; await flow.refresh();
  assert.equal(view.state, 'device'); await flow.cancel(); assert.equal(view.state, 'list');
});
test('busy list displays working and refresh recovers', async () => {
  const { createProviders } = await load();
  let view, busy = true;
  const flow = createProviders({ api: { providers: async () => busy ?
    { status: 409, data: { error: 'busy' } } :
    { status: 200, data: { providers: [], login: null } } },
    render: value => { view = value; } });
  await flow.start();
  assert.equal(view.state, 'working');
  assert.equal(view.message.title, 'Estoy trabajando…');
  busy = false;
  await flow.refresh();
  assert.equal(view.state, 'list');
});
test('provider rejection and conflict explain the server response', async () => {
  const { createProviders } = await load();
  let view, status = 422;
  const api = {
    providers: async () => ({ status: 200, data: {
      providers: [{ id: 'a', name: 'A', api_key: true }], login: null } }),
    providerLogin: async () => ({ status })
  };
  const flow = createProviders({ api, render: value => { view = value; } });
  await flow.start();
  flow.select('a');
  await flow.connect('api_key', 'key');
  assert.equal(view.message.detail, 'Esa clave no me sirve.');
  status = 409;
  await flow.connect('api_key', 'key');
  assert.equal(view.message.detail, 'Ya hay otra conexión en marcha.');
});
test('pending poll does not discard an answer, option, or cancellation', async () => {
  const { createProviders } = await load();
  for (const action of ['answer', 'choose', 'cancel']) {
    let view, release, sent = [];
    const login = { id: 'login', state: action === 'choose' ? 'choose' : 'code' };
    let polling = false;
    const response = { status: 200, data: { providers: [], login } };
    const api = {
      providers: () => polling ? new Promise(resolve => { release = resolve; }) :
        Promise.resolve(response),
      providerAnswer: async (id, value) => { sent.push([id, value]); return { status: 200 }; },
      providerCancel: async id => { sent.push([id]); return { status: 200 }; }
    };
    const flow = createProviders({ api, render: value => { view = value; } });
    await flow.start();
    polling = true;
    const poll = flow.refresh();
    const task = action === 'cancel' ? flow.cancel() : flow.answer('value');
    assert.deepEqual(sent, []);
    polling = false;
    release(response);
    await poll;
    await task;
    assert.equal(sent.length, 1, action);
    assert.equal(sent[0][0], 'login');
    assert.ok(view);
  }
});
test('reset prevents a queued answer after session expiry', async () => {
  const { createProviders } = await load();
  let release, posted = 0;
  let polling = false;
  const response = { status: 200, data: { providers: [], login: { id: 'l', state: 'code' } } };
  const flow = createProviders({ api: {
    providers: () => polling ? new Promise(resolve => { release = resolve; }) :
      Promise.resolve(response),
    providerAnswer: async () => { posted++; return { status: 200 }; }
  }, render: () => {} });
  await flow.start();
  polling = true;
  const poll = flow.refresh();
  const answer = flow.answer('code');
  flow.reset();
  release(response);
  await poll;
  await answer;
  assert.equal(posted, 0);
});
test('refused answer reloads and retains the pending login', async () => {
  const { createProviders } = await load();
  for (const status of [422, 409]) {
    let view, reads = 0;
    const login = { id: 'l', state: 'code' };
    const flow = createProviders({ api: {
      providers: async () => { reads++; return { status: 200, data: { providers: [], login } }; },
      providerAnswer: async () => ({ status })
    }, render: value => { view = value; } });
    await flow.start();
    await flow.answer('bad');
    assert.equal(reads, 2);
    assert.equal(view.state, 'code');
    assert.equal(view.login.id, 'l');
    assert.notEqual(view.message.detail, 'Esa clave no me sirve.');
  }
});
test('cancel and disconnect refusals describe their own actions', async () => {
  const { createProviders } = await load();
  for (const status of [422, 409]) {
    let view;
    let login = { id: 'l', state: 'code' };
    const api = {
      providers: async () => ({ status: 200, data: {
        providers: [{ id: 'a', name: 'A', connected: true }], login } }),
      providerCancel: async () => ({ status }),
      providerLogout: async () => ({ status })
    };
    const flow = createProviders({ api, render: value => { view = value; } });
    await flow.start();
    await flow.cancel();
    assert.equal(view.state, 'code');
    assert.notEqual(view.message.detail, 'Esa clave no me sirve.');
    login = null;
    await flow.refresh();
    flow.disconnect('a');
    await flow.confirmDisconnect();
    assert.equal(view.state, 'confirm-disconnect');
    assert.notEqual(view.message.detail, 'Esa clave no me sirve.');
  }
});
test('provider choose, failure, disconnect, offline and 401', async () => {
  const { createProviders } = await load();
  let view, expired = 0, response = { status: 200, data: { providers: [
    { id: 'a', name: 'A', connected: true } ],
    login: { id: 'l', provider: 'a', state: 'choose', options: [{ id: 'x', label: 'X' }] } } };
  const api = { providers: async () => { if (response instanceof Error) throw response; return response; },
    providerAnswer: async () => ({ status: 200 }), providerLogout: async () => ({ status: 204 }) };
  const flow = createProviders({ api, render: v => { view = v; }, expire: () => expired++ });
  await flow.start(); assert.equal(view.state, 'choose');
  response = { status: 200, data: { providers: [], login: { id: 'l', state: 'failed' } } };
  await flow.answer('x'); assert.equal(view.message.title,
    'No ha salido bien. Probamos otra vez cuando quieras.');
  response = { status: 200, data: { providers: [{ id: 'a', connected: true }], login: null } };
  await flow.refresh(); flow.disconnect('a'); assert.equal(view.state, 'confirm-disconnect');
  await flow.confirmDisconnect(); assert.equal(view.state, 'list');
  response = Error('offline'); await flow.refresh(); assert.equal(view.state, 'error');
  response = { status: 401 }; await flow.refresh(); assert.equal(expired, 1);
});
