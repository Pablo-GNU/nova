const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const root = path.join(__dirname, '..');

async function moduleFile(name) {
  const source = fs.readFileSync(path.join(root, name), 'utf8');
  return import(`data:text/javascript;base64,${Buffer.from(source).toString('base64')}`);
}

test('login states, countdown, password clearing, and logout CSRF', async () => {
  const { createLogin } = await moduleFile('login.js');
  let reply = { status: 401, data: { error: 'rejected' } };
  let pending;
  const calls = [];
  const api = {
    session: async () => ({ status: 401 }),
    login: async (user, password) => {
      calls.push([user, password]);
      return pending ? pending : reply;
    },
    logout: async token => { calls.push(token); return { status: 200 }; }
  };
  const states = [];
  let tick;
  let now = 0;
  let cleared = 0;
  const login = createLogin({ api, render: s => states.push({ ...s }),
    clearPassword: () => cleared++, focusPassword: () => calls.push('focus'),
    now: () => now, setTimer: fn => { tick = fn; return 1; }, clearTimer: () => {} });
  await login.start();
  assert.equal(states.at(-1).state, 'entry');
  await login.submit('a', 'b');
  assert.equal(states.at(-1).message, 'No se pudo entrar. Comprueba tus datos e inténtalo de nuevo.');
  assert.equal(cleared, 1);
  assert.equal(calls.at(-1), 'focus');
  reply = { status: 429, data: { error: 'wait', seconds: 2 } };
  await login.submit('a', 'b');
  assert.equal(states.at(-1).message, 'Espera 2 segundos antes de volver a intentarlo.');
  now = 1000; tick();
  assert.equal(states.at(-1).message, 'Espera 1 segundo antes de volver a intentarlo.');
  now = 2000; tick();
  assert.equal(states.at(-1).state, 'entry');
  reply = { status: 503, data: { error: 'not_configured' } };
  await login.submit('a', 'b');
  assert.equal(states.at(-1).state, 'unconfigured');
  reply = { status: 200, data: { user: '<user>', csrf: 'token' } };
  await login.submit('a', 'b');
  assert.equal(states.at(-1).user, '<user>');
  await login.logout();
  assert.equal(calls.at(-1), 'token');
  let resolve;
  pending = new Promise(r => { resolve = r; });
  const first = login.submit('a', 'b');
  assert.equal(states.at(-1).state, 'sending');
  const before = calls.length;
  await login.submit('a', 'b');
  assert.equal(calls.length, before);
  resolve({ status: 401 });
  await first;
  pending = null;
  api.login = async () => { throw Error('offline'); };
  await login.submit('a', 'b');
  assert.equal(states.at(-1).message, 'No puedo hablar con Nova. Comprueba que estás en casa y vuelve a intentarlo.');
});

test('API sends the documented requests and logout token', async () => {
  const { createApi } = await moduleFile('api.js');
  const calls = [];
  const api = createApi(async (url, options) => {
    calls.push([url, options]);
    return { status: 200, json: async () => ({ user: 'a', csrf: 'b' }) };
  });
  assert.deepEqual(await api.session(), { status: 200, data: { user: 'a', csrf: 'b' } });
  await api.login('a', 'secret');
  await api.logout('b');
  assert.deepEqual(calls, [
    ['/api/session', undefined],
    ['/api/login', { method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ user: 'a', password: 'secret' }) }],
    ['/api/logout', { method: 'POST', headers: { 'X-Nova-CSRF': 'b' } }]
  ]);
});

test('static files respect CSP and avoid unsafe DOM interpolation', () => {
  const html = fs.readFileSync(path.join(root, 'index.html'), 'utf8');
  assert.doesNotMatch(html, /<script(?![^>]*\bsrc=)|\sstyle\s*=|<style\b/i);
  for (const name of ['index.html', 'app.css', 'app.js', 'api.js', 'login.js']) {
    const source = fs.readFileSync(path.join(root, name), 'utf8');
    assert.doesNotMatch(source, /https?:\/\//i);
    assert.doesNotMatch(source, /innerHTML/);
  }
});
