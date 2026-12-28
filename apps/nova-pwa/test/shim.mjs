import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import vm from 'node:vm';

async function setup(options = {}) {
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
  const document = { visibilityState:'visible', addEventListener(name, fn) { listeners[name] = fn; }, createElement(tag) { const el = {tag, style:{}, events:{}, addEventListener(name, fn) { this.events[name] = fn; }, click() { this.clicked = true; }}; elements.push(el); return el; } };
  if (options.onUnpaired) window.novaPwa = {onUnpaired:options.onUnpaired};
  vm.runInNewContext(source, {window, document, WebSocket, fetch:options.fetch || (async () => ({ok:true, json:async () => ({paired:true})})), setTimeout, clearTimeout, Math, encodeURIComponent, Uint8Array, btoa: s => Buffer.from(s, 'binary').toString('base64')});
  await new Promise(resolve => setImmediate(resolve));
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
  const {window, sockets, listeners} = await setup();
  const events = [];
  for (const name of ['conn-state', 'conversation-sync', 'attention-refresh']) {
    await window.__TAURI__.event.listen(name, event => events.push([name, event.payload?.state]));
  }
  sockets[0].message({event:'ready', payload:{}});
  sockets[0].closeWith(1006);
  listeners.pageshow();
  sockets[1].message({event:'ready', payload:{}});
  assert.ok(events.some(e => e[0] === 'conn-state' && e[1] === 'Conectado'));
  assert.ok(events.some(e => e[0] === 'conn-state' && e[1] === 'Sin conexión'));
  assert.ok(events.some(e => e[0] === 'conversation-sync'));
  assert.ok(events.some(e => e[0] === 'attention-refresh'));
});

test('local table includes every device command', async () => {
  const commands = await readFile(new URL('../../nova-control/tools/test-command-list.cjs', import.meta.url), 'utf8');
  const source = await readFile(new URL('../shim.js', import.meta.url), 'utf8');
  const table = source.split('const local = {')[1].split('\n  };')[0];
  const names = [...commands.matchAll(/^\s*(\w+): \['device',/gm)].map(m => m[1]);
  assert.ok(names.length > 0);
  for (const name of names) assert.match(table, new RegExp('\\b' + name + '\\s*:'));
});

test('device commands return local results and downloads use encoded identifiers', async () => {
  const {window, sockets, elements} = await setup();
  const invoke = window.__TAURI__.core.invoke;
  for (const cmd of ['settings_set_widget', 'settings_set_autostart', 'settings_set_core_alternative', 'settings_set_voice_input', 'settings_set_voice_output', 'avatar_resize', 'avatar_open_main']) assert.equal(await invoke(cmd), null);
  const devices = await invoke('voice_devices');
  assert.equal(devices.inputs[0], 'Predeterminado');
  assert.equal(devices.missing_notice, 'No se encontró el dispositivo seleccionado; uso el predeterminado.');
  await assert.rejects(invoke('voice_test_tone'), e => e === 'No disponible todavía');
  await assert.rejects(invoke('voice_test_microphone'), e => e === 'No disponible todavía');
  assert.equal(await invoke('file_save_as', {path:'a/b'}), null);
  assert.equal(elements[0].href, '/api/file/a%2Fb?download=1');
  assert.equal(elements[0].clicked, true);
  assert.equal(sockets[0].sent.length, 0);
});

test('picker clicks synchronously and uploads chunks in order', async () => {
  const {window, sockets, elements} = await setup();
  sockets[0].message({event:'ready', payload:{}});
  const progress = [];
  await window.__TAURI__.event.listen('file-upload-progress', e => progress.push(e.payload.sent));
  const result = window.__TAURI__.core.invoke('files_pick');
  assert.equal(elements[0].clicked, true);
  assert.equal(elements[0].multiple, true);
  const bytes = new Uint8Array(262145).fill(65);
  elements[0].files = [{name:'a.txt', size:bytes.length, slice(start,end) { return {arrayBuffer: async () => bytes.slice(start,end).buffer}; }}];
  elements[0].events.change();
  const socket = sockets[0];
  assert.equal(socket.sent[0].cmd, 'begin_upload');
  socket.message({id:socket.sent[0].id, ok:{token:'t'}});
  for (const [index, offset, length] of [[1,0,262144],[2,262144,1]]) {
    await new Promise(resolve => setImmediate(resolve));
    const call = socket.sent[index];
    assert.equal(call.cmd, 'append_upload');
    assert.equal(call.args.offset, offset);
    assert.equal(Buffer.from(call.args.data, 'base64').length, length);
    socket.message({id:call.id, ok:null});
  }
  await new Promise(resolve => setImmediate(resolve));
  const finish = socket.sent[3];
  assert.equal(finish.cmd, 'finish_upload');
  socket.message({id:finish.id, ok:{token:'t', name:'a.txt', size:bytes.length}});
  const picked = await result;
  assert.equal(picked[0].token, 't');
  assert.deepEqual(progress, [262144,262145]);
});

test('unpaired session calls hook before any socket', async () => {
  let called = 0, request;
  const {sockets} = await setup({onUnpaired: () => called++, fetch:async (url, opts) => { request = [url, opts]; return {ok:true, json:async () => ({paired:false})}; }});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(request[0], '/api/session');
  assert.equal(request[1].credentials, 'same-origin');
  assert.equal(request[1].cache, 'no-store');
  assert.equal(called, 1);
  assert.equal(sockets.length, 0);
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
