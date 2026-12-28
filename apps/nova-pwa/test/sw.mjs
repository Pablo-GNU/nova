import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

function setup(windows = [], badgeError = false) {
  const handlers = {}, shown = [], badges = [], opened = [];
  const self = { addEventListener: (name, fn) => handlers[name] = fn, skipWaiting() {},
    location: { origin: 'https://nova.test' },
    navigator: { setAppBadge: async n => { badges.push(n); if (badgeError) throw Error(); } },
    registration: { showNotification: async (...args) => shown.push(args) },
    clients: { claim: async () => {}, matchAll: async () => windows, openWindow: async path => opened.push(path) } };
  vm.runInNewContext(readFileSync(new URL('../../../crates/nova-core/pwa/sw.js', import.meta.url), 'utf8'), { self, URL });
  async function fire(name, fields = {}) { let promise; handlers[name]({ ...fields, waitUntil(p) { promise = p; } }); assert.ok(promise && typeof promise.then === 'function'); await promise; }
  return { fire, shown, badges, opened };
}
for (const [name, data, title, body, tag] of [
  ['complete', {title:'Hola', body:'Pendiente', tag:'a', count:3}, 'Hola', 'Pendiente', 'a'],
  ['without tag', {title:'Hola', body:'Pendiente'}, 'Hola', 'Pendiente', undefined],
  ['broken', 'broken', 'Nova', 'Tienes algo pendiente.', undefined],
  ['none', null, 'Nova', 'Tienes algo pendiente.', undefined]
]) test(`push ${name}`, async () => {
  const s = setup([], true); await s.fire('push', { data: data ? {json() { if (data === 'broken') throw Error(); return data; }} : null });
  assert.equal(s.shown.length, 1); assert.equal(s.shown[0][0], title); assert.equal(s.shown[0][1].body, body); assert.equal(s.shown[0][1].tag, tag); assert.equal(s.shown[0][1].icon, '/icon-192.png');
  if (name === 'complete') assert.deepEqual(s.badges, [3]);
});
test('click focuses and messages an app window', async () => {
  let focused = 0, closed = 0, message; const s = setup([{url:'https://nova.test/', focus: async () => focused++, postMessage: m => message = m}]);
  await s.fire('notificationclick', {notification:{data:{target:'attention'}, close(){closed++;}}});
  assert.equal(closed, 1); assert.equal(focused, 1); assert.equal(message.type, 'nova-open');
  assert.equal(message.url, 'nova://notifications'); assert.equal(message.target, undefined);
});
test('click opens notification list without a window, ignoring payload URLs', async () => { const s = setup(); await s.fire('notificationclick', {notification:{data:{url:'https://evil.test'}, close(){}}}); assert.deepEqual(s.opened, ['/?open=nova%3A%2F%2Fnotifications']); });
