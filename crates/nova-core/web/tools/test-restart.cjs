const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
async function load() {
  const source = fs.readFileSync(path.join(__dirname, '..', 'restart.js'), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}
async function setup(instance = 'old') {
  const { createRestart } = await load();
  let time = 0, id = 0, view, posts = 0, expired = [];
  const timers = new Map();
  const answers = [{ status: 200, data: { instance } }];
  const flow = createRestart({ api: {
    restartStatus: async () => ({ status: 200, data: { running: [] } }),
    restart: async () => { posts++; return { status: 202 }; },
    session: async () => {
      const answer = answers.shift();
      if (answer instanceof Error) throw answer;
      return await answer;
    }
  }, render: value => { view = value; }, expire: message => expired.push(message),
  now: () => time, setTimer: (fn, delay) => {
    timers.set(++id, { fn, at: time + delay });
    return id;
  }, clearTimer: key => timers.delete(key) });
  async function advance(ms) {
    const end = time + ms;
    while (true) {
      const next = [...timers].sort((a, b) => a[1].at - b[1].at)[0];
      if (!next || next[1].at > end) break;
      timers.delete(next[0]);
      time = next[1].at;
      await next[1].fn();
    }
    time = end;
  }
  await flow.start();
  assert.equal(view.state, 'confirm');
  await flow.confirm();
  return { flow, answers, advance, timers, view: () => view,
    posts: () => posts, expired };
}
test('restart distinguishes unsupported, busy and network errors', async () => {
  const { createRestart } = await load();
  for (const [response, expected] of [
    [{ status: 503, data: { error: 'unsupported' } },
      { title: 'No puedo reiniciarme desde aquí.',
        detail: 'Nova no está funcionando como servicio en este servidor.' }],
    [{ status: 409, data: { error: 'busy' } },
      { title: 'Ahora no puedo reiniciarme.',
        detail: 'Hay una actualización o un reinicio en marcha.' }],
    [new Error('offline'),
      { title: 'No puedo hablar con Nova.', detail: 'Comprueba la conexión.' }]
  ]) {
    let view;
    const flow = createRestart({ api: {
      restartStatus: async () => ({ status: 200, data: { running: [] } }),
      session: async () => ({ status: 200, data: {} }),
      restart: async () => { if (response instanceof Error) throw response; return response; }
    }, render: value => { view = value; } });
    await flow.start(); await flow.confirm();
    assert.equal(view.state, 'error');
    assert.deepEqual(view.message, expected);
  }
});
test('restart API sends explicit confirmation with CSRF', async () => {
  const source = fs.readFileSync(path.join(__dirname, '..', 'api.js'), 'utf8');
  const encoded = Buffer.from(source).toString('base64');
  const { createApi } = await import(`data:text/javascript;base64,${encoded}`);
  let request;
  const api = createApi(async (url, options) => {
    request = { url, options };
    return { status: 202, json: async () => ({}) };
  });
  const result = await api.restart('csrf-token');
  assert.equal(result.status, 202);
  assert.equal(request.url, '/api/restart');
  assert.equal(request.options.method, 'POST');
  assert.equal(request.options.headers['X-Nova-CSRF'], 'csrf-token');
  assert.deepEqual(JSON.parse(request.options.body), { confirm: true });
});
test('restart confirms a different instance, but not the same instance', async () => {
  const h = await setup();
  h.answers.push({ status: 200, data: { instance: 'old' } },
    { status: 200, data: { instance: 'new' } });
  await h.advance(2000);
  assert.equal(h.view().state, 'waiting');
  await h.advance(2000);
  assert.equal(h.view().state, 'done');
  assert.equal(h.posts(), 1);
});
test('503 followed by a legacy 200 confirms recovery', async () => {
  const h = await setup();
  h.answers.push({ status: 503 }, { status: 200, data: {} });
  await h.advance(2000);
  assert.equal(h.view().state, 'waiting');
  await h.advance(2000);
  assert.equal(h.view().state, 'done');
});
test('same instance never confirms recovery even after a disruption', async () => {
  for (const status of [502, 503, 504]) {
    const h = await setup();
    h.answers.push({ status }, { status: 200, data: { instance: 'old' } },
      { status: 200, data: { instance: 'new' } });
    await h.advance(4000);
    assert.equal(h.view().state, 'waiting');
    await h.advance(2000);
    assert.equal(h.view().state, 'done');
  }
});
test('401 always expires with the appropriate message', async () => {
  const h = await setup();
  h.answers.push({ status: 503 }, { status: 401 });
  await h.advance(4000);
  assert.deepEqual(h.expired, ['Ya estoy de vuelta. Entra otra vez.']);
  const other = await setup();
  other.answers.push({ status: 401 });
  await other.advance(2000);
  assert.deepEqual(other.expired, [undefined]);
});
test('unknown instances need disruption, even after a successful response', async () => {
  const h = await setup(null);
  h.answers.push({ status: 200, data: { instance: 'new' } }, new Error('offline'),
    { status: 200, data: { instance: 'new' } });
  await h.advance(2000);
  assert.equal(h.view().state, 'waiting');
  await h.advance(4000);
  assert.equal(h.view().state, 'done');
});
test('timeout stops polling and checking again does not restart Nova', async () => {
  const h = await setup();
  for (let i = 0; i < 60; i++) h.answers.push({ status: 200, data: { instance: 'old' } });
  await h.advance(120000);
  assert.equal(h.view().state, 'unconfirmed');
  assert.equal(h.view().message.detail, 'No he podido confirmar el reinicio. Mira el servidor.');
  assert.equal(h.timers.size, 0);
  h.flow.checkAgain();
  assert.equal(h.view().state, 'waiting');
  h.answers.length = 0;
  h.answers.push({ status: 200, data: { instance: 'new' } });
  await h.advance(2000);
  assert.equal(h.view().state, 'done');
  assert.equal(h.posts(), 1);
});
test('late rejection from a stopped generation cannot confirm the next one', async () => {
  const h = await setup();
  let reject;
  h.answers.push(new Promise((_, fail) => { reject = fail; }));
  const pending = h.advance(2000);
  await Promise.resolve();
  h.flow.stop();
  h.answers.push({ status: 200, data: { instance: 'old' } });
  await h.flow.start();
  await h.flow.confirm();
  reject(new Error('late'));
  await pending;
  h.answers.push({ status: 200, data: {} });
  await h.advance(2000);
  assert.equal(h.view().state, 'waiting');
});
test('restart status connection errors can be retried', async () => {
  const { createRestart } = await load();
  let view, offline = true;
  const flow = createRestart({ api: { restartStatus: async () => {
    if (offline) throw Error('offline');
    return { status: 200, data: { running: [] } };
  } }, render: value => { view = value; } });
  await flow.start();
  assert.equal(view.state, 'error');
  offline = false;
  await flow.start();
  assert.equal(view.state, 'confirm');
});
test('stop clears busy without letting an old request clear the new one', async () => {
  const { createRestart } = await load();
  const pending = [];
  let view;
  const flow = createRestart({ api: { restartStatus: () => new Promise(resolve => {
    pending.push(resolve);
  }) }, render: value => { view = value; } });
  const first = flow.start();
  flow.stop();
  const second = flow.start();
  assert.equal(pending.length, 2);
  pending[0]({ status: 200, data: { running: [] } });
  await first;
  await flow.start();
  assert.equal(pending.length, 2);
  pending[1]({ status: 200, data: { running: [] } });
  await second;
  assert.equal(view.state, 'confirm');
});
test('product scripts never read URL query parameters', () => {
  const root = path.join(__dirname, '..');
  for (const file of fs.readdirSync(root).filter(name => name.endsWith('.js'))) {
    assert.doesNotMatch(fs.readFileSync(path.join(root, file), 'utf8'), /location\.search/);
  }
});
