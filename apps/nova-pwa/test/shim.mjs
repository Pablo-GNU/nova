import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

async function setup() {
  const source = await readFile(new URL('../shim.js', import.meta.url), 'utf8');
  const sockets = [];
  class WebSocket {
    constructor(url, protocol) { this.url = url; this.protocol = protocol; this.sent = []; this.readyState = 0; sockets.push(this); }
    send(data) { this.sent.push(typeof data === 'string' ? JSON.parse(data) : data); }
    message(data) { this.onmessage({data: JSON.stringify(data)}); }
    binary(data) { this.onmessage({data}); }
    closeWith(code) { this.onclose({code}); }
  }
  const listeners = {};
  const window = { location: {protocol:'https:', host:'nova.test'}, addEventListener(name, fn) { listeners[name] = fn; } };
  const elements = [];
  const document = { visibilityState:'visible', addEventListener(name, fn) { listeners[name] = fn; }, createElement(tag) { const el = {tag, click() { this.clicked = true; }}; elements.push(el); return el; } };
  vm.runInNewContext(source, {window, document, WebSocket, setTimeout, clearTimeout, Math, encodeURIComponent});
  return {window, sockets, listeners, elements};
}

test('calls wait for ready, preserve order and propagate string errors', async () => {
  const {window, sockets} = await setup();
  const socket = sockets[0];
  assert.equal(socket.url, 'wss://nova.test/api/socket');
  assert.equal(socket.protocol, 'nova.pwa.1');
  const a = window.__TAURI__.core.invoke('first', {x: 1});
  const b = window.__TAURI__.core.invoke('second');
  assert.equal(socket.sent.length, 0);
  socket.message({event:'ready', payload:{}});
  assert.equal(socket.sent.length, 2);
  assert.equal(socket.sent[0].cmd, 'first');
  assert.equal(socket.sent[1].cmd, 'second');
  socket.message({id:socket.sent[0].id, ok:42});
  socket.message({id:socket.sent[1].id, err:'fallo'});
  assert.equal(await a, 42);
  await assert.rejects(b, error => error === 'fallo');
});

test('events can be unlistened and pending calls fail on disconnect', async () => {
  const {window, sockets} = await setup();
  const socket = sockets[0];
  const seen = [];
  const unlisten = await window.__TAURI__.event.listen('sample', event => seen.push(event.payload));
  socket.message({event:'ready', payload:{}});
  socket.message({event:'sample', payload:1});
  unlisten();
  socket.message({event:'sample', payload:2});
  assert.deepEqual(seen, [1]);
  const result = window.__TAURI__.core.invoke('waiting');
  window.novaPwa = {onUnpaired() {}};
  socket.closeWith(4001);
  await assert.rejects(result, error => error === 'Sin conexión');
});

test('listener errors are isolated and audio uses the public hook', async () => {
  const {window, sockets} = await setup();
  const received = [];
  window.novaPwa.onAudio = bytes => received.push(bytes);
  await window.__TAURI__.event.listen('sample', () => { throw Error('listener'); });
  await window.__TAURI__.event.listen('sample', e => received.push(e.payload));
  sockets[0].message({event:'ready', payload:{}});
  sockets[0].message({event:'sample', payload:3});
  const bytes = new Uint8Array([1, 2]);
  sockets[0].binary(bytes);
  window.novaPwa.sendAudio(bytes);
  assert.deepEqual(received, [3, bytes]);
  assert.equal(sockets[0].sent.at(-1), bytes);
});

test('ready and disconnect emit socket connection state and reconnection refreshes', async () => {
  const {window, sockets} = await setup();
  const events = [];
  for (const name of ['conn-state', 'conversation-sync', 'attention-refresh']) {
    await window.__TAURI__.event.listen(name, event => events.push([name, event.payload?.state]));
  }
  sockets[0].message({event:'ready', payload:{}});
  sockets[0].closeWith(4001);
  assert.ok(events.some(e => e[0] === 'conn-state' && e[1] === 'Conectado'));
  assert.ok(events.some(e => e[0] === 'conn-state' && e[1] === 'Sin conexión'));
  assert.ok(events.some(e => e[0] === 'conversation-sync'));
  assert.ok(events.some(e => e[0] === 'attention-refresh'));
});

test('mobile-only commands reject locally and downloads use encoded identifiers', async () => {
  const {window, sockets, elements} = await setup();
  const invoke = window.__TAURI__.core.invoke;
  for (const cmd of ['settings_set_widget', 'avatar_resize', 'avatar_open_main']) {
    await assert.rejects(invoke(cmd), e => e === 'No disponible en esta plataforma.');
  }
  await assert.rejects(invoke('settings_set_autostart'), e => e === 'El inicio automático solo está disponible en Windows.');
  await invoke('file_save_as', {path:'a/b'});
  assert.equal(elements[0].href, '/api/file/a%2Fb?download=1');
  assert.equal(elements[0].clicked, true);
  assert.equal(sockets[0].sent.length, 0);
});

test('replacement and revocation call their hooks', async () => {
  for (const [code, hook] of [[4000, 'onReplaced'], [4001, 'onUnpaired']]) {
    const {window, sockets} = await setup();
    let called = 0;
    window.novaPwa = {[hook]: () => called++};
    sockets[0].closeWith(code);
    assert.equal(called, 1);
  }
});
