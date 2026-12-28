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
    message(data) { if (data.event === 'ready') this.readyState = 1; this.onmessage({data: JSON.stringify(data)}); }
    binary(data) { this.onmessage({data}); }
    closeWith(code) { this.onclose({code}); }
    close() { this.closed = true; this.readyState = 3; }
  }
  const listeners = {};
  const location = new URL(options.url || 'https://nova.test/');
  const replaced = [];
  const window = { location, history:{state:null, replaceState(_state, _title, url) { replaced.push(url); }}, addEventListener(name, fn) { listeners[name] = fn; } };
  const elements = [];
  const document = { visibilityState:'visible', addEventListener(name, fn) { listeners[name] = fn; }, createElement(tag) { const el = {tag, style:{}, events:{}, addEventListener(name, fn) { this.events[name] = fn; }, click() { this.clicked = true; }}; if (options.cancelSupported && tag === 'input') el.oncancel = null; elements.push(el); return el; } };
  if (options.onUnpaired) window.novaPwa = {onUnpaired:options.onUnpaired};
  vm.runInNewContext(source, {window, document, URL, WebSocket, AbortController, fetch:options.fetch || (async () => ({ok:true, json:async () => ({paired:true})})), setTimeout:options.clock?.setTimeout || setTimeout, clearTimeout:options.clock?.clearTimeout || clearTimeout, Date:options.clock?.Date || Date, Math:options.math || Math, encodeURIComponent, Uint8Array, btoa: s => Buffer.from(s, 'binary').toString('base64')});
  await new Promise(resolve => setImmediate(resolve));
  return {window, document, sockets, listeners, elements, replaced};
}

async function uploadProgressSetup() {
  const clock = fakeClock(), s = await setup({clock});
  const nodes = [], box = {}, parent = {insertBefore(node) { this.node = node; }}; box.parentNode = parent;
  s.document.getElementById = id => id === 'chat-form' ? box : null;
  const original = s.document.createElement;
  s.document.createElement = tag => {
    if (tag === 'input') return original(tag);
    const node = {tag, children:[], style:{}, attributes:{}, append(...items) { this.children.push(...items); }, setAttribute(k,v) { this.attributes[k] = String(v); }, remove() { this.removed = true; }};
    nodes.push(node); return node;
  };
  vm.runInNewContext(await readFile(new URL('../progress.js', import.meta.url), 'utf8'), {window:s.window, document:s.document, setTimeout:clock.setTimeout, clearTimeout:clock.clearTimeout});
  s.sockets[0].message({event:'ready',payload:{}});
  return {...s, clock, nodes, parent};
}
for (const failed of [false, true]) test(`picker ${failed ? 'failure' : 'success'} reaches progress UI`, async () => {
  const s = await uploadProgressSetup(), events = [];
  await s.window.__TAURI__.event.listen('file-upload-progress', e => events.push({...e.payload}));
  const result = s.window.__TAURI__.core.invoke('files_pick');
  const rejected = failed ? assert.rejects(result, e => e === 'falló') : null;
  const bytes = new Uint8Array([1, 2]);
  s.elements[0].files = [{name:'foto.png', size:2, slice:() => ({arrayBuffer:async () => bytes.buffer})}]; s.elements[0].events.change();
  const socket = s.sockets[0]; socket.message({id:socket.sent[0].id,ok:{token:'t'}});
  await new Promise(resolve => setImmediate(resolve)); socket.message({id:socket.sent[1].id,ok:null});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(s.nodes.find(n => n.attributes.role === 'progressbar').attributes['aria-valuenow'], '100');
  assert.ok(s.nodes.some(n => n.textContent === 'foto.png · 100%'));
  socket.message(failed ? {id:socket.sent[2].id,err:'falló'} : {id:socket.sent[2].id,ok:{token:'t',name:'foto.png',size:2}});
  if (failed) {
    await rejected; assert.equal(events.at(-1).state, 'failed'); assert.ok(s.nodes.some(n => n.textContent === 'No se pudo subir foto.png.')); assert.notEqual(s.parent.node.removed,true);
    s.clock.tick(4999); assert.notEqual(s.parent.node.removed,true); s.clock.tick(1); assert.equal(s.parent.node.removed,true);
  } else {
    assert.equal((await result)[0].name, 'foto.png'); assert.equal(events.at(-1).state, 'done'); assert.equal(s.parent.node.removed,true);
  }
  assert.deepEqual(events.at(-1), {name:'foto.png',sent:2,total:2,state:failed?'failed':'done'});
});
test('file opener uses a gesture-bound safe link and rejects without activation', async () => {
  const s = await setup(); s.window.navigator = {userActivation:{isActive:true}};
  await s.window.__TAURI__.opener.openPath('a/b');
  assert.equal(s.elements[0].href, '/api/file/a%2Fb'); assert.equal(s.elements[0].target, '_blank'); assert.equal(s.elements[0].rel, 'noopener'); assert.equal(s.elements[0].clicked, true);
  assert.equal(s.window.__TAURI__.core.convertFileSrc('a/b'), '/api/file/a%2Fb');
  s.window.navigator.userActivation.isActive = false;
  await assert.rejects(s.window.__TAURI__.opener.openPath('a/b'), e => e === 'No se pudo abrir el archivo. Usa Guardar.');
});
test('deep links validate, queue, unlisten and consume the initial URL once', async () => {
  const s = await setup({url:'https://nova.test/?keep=1&open=nova%3A%2F%2Fnotifications#part'});
  assert.equal((await s.window.__TAURI__.deepLink.getCurrent())[0], 'nova://notifications');
  assert.equal(await s.window.__TAURI__.deepLink.getCurrent(), null);
  assert.equal(s.replaced[0], '/?keep=1#part');
  const seen = []; s.window.novaPwa.openUrl('nova://files');
  const unlisten = await s.window.__TAURI__.deepLink.onOpenUrl(urls => seen.push(urls[0]));
  for (const url of ['nova://notifications/12', 'NOVA://schedules/a-b_/', 'nova://files/',
    'https://evil.test', 'nova://notifications/0', 'nova://notifications/9007199254740992']) s.window.novaPwa.openUrl(url);
  unlisten();
  assert.deepEqual(seen, ['nova://files','nova://notifications/12','NOVA://schedules/a-b_/','nova://files/']);
  const bad = await setup({url:'https://nova.test/?open=https%3A%2F%2Fevil.test'});
  assert.equal(await bad.window.__TAURI__.deepLink.getCurrent(), null);
  assert.equal(bad.replaced[0], '/');
});

test('cold notification waits for attention view and queued core invocation', async () => {
  const s = await setup({url:'https://nova.test/?open=nova%3A%2F%2Fnotifications'});
  const source = await readFile(new URL('../../nova-control/dist/deep-link.js', import.meta.url), 'utf8');
  const context = {window:s.window}; vm.runInNewContext(source, context);
  const attentionSource = await readFile(new URL('../../nova-control/dist/attention.js', import.meta.url), 'utf8');
  vm.runInNewContext(attentionSource, context);
  const actualView = s.window.Attention.create({list:async () => ({items:[]})});
  const view = (async () => { await s.window.__TAURI__.core.invoke('attention_list'); return actualView; })();
  const started = s.window.DeepLinkRouter.start({listen:s.window.__TAURI__.deepLink.onOpenUrl, current:s.window.__TAURI__.deepLink.getCurrent, view});
  await new Promise(resolve => setImmediate(resolve)); assert.equal(actualView.state().open, false); assert.equal(s.sockets[0].sent.length, 0);
  s.sockets[0].message({event:'ready',payload:{}}); const call=s.sockets[0].sent[0];
  assert.equal(call.cmd, 'attention_list'); s.sockets[0].message({id:call.id,ok:{items:[]}});
  await started; assert.equal(actualView.state().open, true); assert.equal(actualView.state().count, 0);
});

function fakeClock() {
  let now = 0, id = 0;
  const timers = new Map();
  return {
    Date: {now: () => now},
    setTimeout(fn, delay) { const key = ++id; timers.set(key, {fn, at:now + delay}); return key; },
    clearTimeout(key) { timers.delete(key); },
    tick(ms) { const end = now + ms; for (;;) { const next = [...timers].filter(([,t]) => t.at <= end).sort((a,b) => a[1].at-b[1].at)[0]; if (!next) break; now = next[1].at; timers.delete(next[0]); next[1].fn(); } now = end; }
  };
}

test('first ready after a failed startup refreshes pages', async () => {
  const clock = fakeClock(), math = Object.create(Math); math.random = () => 0.5;
  let attempts = 0;
  const {window, sockets} = await setup({clock, math, fetch:async () => { if (!attempts++) throw Error('offline'); return {ok:true, json:async () => ({paired:true})}; }});
  const seen = [];
  for (const name of ['conn-state','attention-refresh','conversation-sync']) await window.__TAURI__.event.listen(name, e => seen.push([name, e.payload]));
  clock.tick(500); await new Promise(resolve => setImmediate(resolve));
  sockets[0].message({event:'ready',payload:{}});
  assert.ok(seen.some(([n,p]) => n === 'conn-state' && p.state === 'Conectado'));
  assert.ok(seen.some(([n]) => n === 'attention-refresh'));
  assert.ok(seen.some(([n]) => n === 'conversation-sync'));
});

test('session fetch times out and old checks restart on online, pageshow or visibility', async () => {
  for (const event of ['online','pageshow','visibilitychange']) {
    const clock = fakeClock(), math = Object.create(Math); math.random = () => 0.5;
    const signals = [];
    const {listeners} = await setup({clock, math, fetch:(_url,{signal}) => { signals.push(signal); return new Promise((resolve,reject) => signal.addEventListener('abort', () => reject(Error('abort')))); }});
    assert.equal(signals.length, 1);
    clock.tick(3001); listeners[event]();
    await new Promise(resolve => setImmediate(resolve));
    assert.equal(signals[0].aborted, true); assert.equal(signals.length, 2);
    clock.tick(10000); await new Promise(resolve => setImmediate(resolve));
    assert.equal(signals[1].aborted, true);
    clock.tick(500); await new Promise(resolve => setImmediate(resolve));
    assert.equal(signals.length, 3);
  }
});

test('voice methods run synchronously and reset on disconnect', async () => {
  const {window, sockets} = await setup(); sockets[0].message({event:'ready',payload:{}});
  const methods = [], voice = {};
  for (const name of ['start','stop','cancel']) voice[name] = call => { methods.push(name); return call('voice_' + name, {x:1}); };
  voice.reset = () => methods.push('reset'); window.novaPwa.voice = voice;
  for (const [command, name] of [['voice_listen_start','start'],['voice_listen_stop','stop'],['voice_listen_cancel','cancel']]) {
    const result = window.__TAURI__.core.invoke(command);
    assert.equal(methods.at(-1), name);
    const sent = sockets[0].sent.at(-1); assert.equal(sent.cmd, 'voice_' + name);
    sockets[0].message({id:sent.id,ok:1}); assert.equal(await result, 1);
  }
  sockets[0].closeWith(4001); assert.equal(methods.at(-1), 'reset');
});

test('voice commands without a voice adapter still go to core', async () => {
  const {window, sockets} = await setup(); sockets[0].message({event:'ready',payload:{}});
  const response = window.__TAURI__.core.invoke('voice_listen_start');
  const call = sockets[0].sent.at(-1); assert.equal(call.cmd, 'voice_listen_start');
  sockets[0].message({id:call.id,ok:true}); assert.equal(await response, true);
});

test('picker waits for native cancel or slow fallback and reports a late selection', async () => {
  const clock = fakeClock(), native = await setup({clock,cancelSupported:true});
  const a = native.window.__TAURI__.core.invoke('files_pick');
  assert.equal(native.listeners.focus, undefined);
  clock.tick(60000); native.elements[0].events.cancel(); assert.equal((await a).length, 0);
  let notice = '';
  const clock2 = fakeClock(), late = await setup({clock:clock2});
  late.window.alert = message => { notice = message; };
  const c = late.window.__TAURI__.core.invoke('files_pick');
  late.listeners.focus(); clock2.tick(30000); assert.equal((await c).length, 0);
  late.elements[0].files = [{name:'late'}]; late.elements[0].events.change();
  assert.ok(notice);
});

test('silent pending call probes and closes only after the grace period', async () => {
  const clock = fakeClock(), {window, sockets} = await setup({clock});
  sockets[0].message({event:'ready',payload:{}});
  const pending = window.__TAURI__.core.invoke('slow');
  const rejected = assert.rejects(pending, e => e === 'Sin conexión');
  clock.tick(14999); assert.equal(sockets[0].sent.length, 1);
  clock.tick(1); assert.equal(sockets[0].sent.at(-1).cmd, 'bridge_snapshot');
  clock.tick(9000); sockets[0].binary(new Uint8Array([1]));
  clock.tick(1000); assert.notEqual(sockets[0].closed, true);
  clock.tick(14000); assert.equal(sockets[0].sent.at(-1).cmd, 'bridge_snapshot');
  clock.tick(10000); assert.equal(sockets[0].closed, true);
  await rejected;
});

test('online probes an open socket immediately and times out after five seconds', async () => {
  const clock = fakeClock(), {window, sockets, listeners} = await setup({clock});
  sockets[0].message({event:'ready',payload:{}});
  const pending = window.__TAURI__.core.invoke('slow');
  const rejected = assert.rejects(pending, e => e === 'Sin conexión');
  listeners.online(); assert.equal(sockets[0].sent.at(-1).cmd, 'bridge_snapshot');
  clock.tick(5000); assert.equal(sockets[0].closed, true); await rejected;
});

test('visible after long background replaces stale socket and rejects pending calls', async () => {
  const clock = fakeClock();
  const {window, document, sockets, listeners} = await setup({clock});
  sockets[0].message({event:'ready', payload:{}});
  document.visibilityState = 'hidden'; listeners.visibilitychange();
  const pending = window.__TAURI__.core.invoke('chat_send');
  clock.tick(20001);
  document.visibilityState = 'visible'; listeners.visibilitychange();
  await assert.rejects(pending, e => e === 'Sin conexión');
  assert.equal(sockets[0].closed, true);
  assert.equal(sockets.length, 2);
  sockets[0].closeWith(1006);
  sockets[1].message({event:'ready', payload:{}});
  const next = window.__TAURI__.core.invoke('another');
  assert.equal(sockets[1].sent.length, 1);
  sockets[1].message({id:sockets[1].sent[0].id, ok:9});
  assert.equal(await next, 9);
});

test('a pre-ready close rechecks pairing and session errors reject pending calls', async () => {
  const clock = fakeClock(); let n = 0, unpaired = 0;
  const {window, sockets, listeners} = await setup({clock, onUnpaired:() => unpaired++, fetch:async () => ({ok:true, json:async () => ({paired:++n === 1})})});
  sockets[0].closeWith(1006);
  listeners.online();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(n, 2); assert.equal(unpaired, 1); assert.equal(sockets.length, 1);
  let rejectFetch;
  const other = await setup({clock:fakeClock(), fetch:() => new Promise((_, reject) => { rejectFetch = reject; })});
  const pending = other.window.__TAURI__.core.invoke('chat_send');
  rejectFetch(Error('offline'));
  await assert.rejects(pending, e => e === 'Sin conexión');
});

test('reconnect backoff steps and single active socket', async () => {
  const clock = fakeClock(), math = Object.create(Math); math.random = () => 0.5;
  const {sockets, listeners} = await setup({clock, math});
  for (const [i, delay] of [500,1000,2000,5000,10000,10000].entries()) {
    sockets[i].closeWith(1006);
    clock.tick(delay - 1); assert.equal(sockets.length, i + 1);
    clock.tick(1); await new Promise(resolve => setImmediate(resolve));
    assert.equal(sockets.length, i + 2);
    listeners.online(); listeners.pageshow(); assert.equal(sockets.length, i + 2);
  }
});

test('picker cancel, focus timeout, and second-piece error', async () => {
  const clock = fakeClock();
  const {window, sockets, elements, listeners} = await setup({clock});
  sockets[0].message({event:'ready', payload:{}});
  let pending = window.__TAURI__.core.invoke('files_pick');
  elements[0].events.cancel(); assert.equal((await pending).length, 0);
  pending = window.__TAURI__.core.invoke('files_pick');
  listeners.focus(); clock.tick(30000); assert.equal((await pending).length, 0);
  const bytes = new Uint8Array(262145);
  pending = window.__TAURI__.core.invoke('files_pick');
  elements[2].files = [{name:'x',size:bytes.length,slice(a,b) { return {arrayBuffer:async () => bytes.slice(a,b).buffer}; }}];
  elements[2].events.change();
  const s = sockets[0]; s.message({id:s.sent[0].id,ok:{token:'t'}});
  await new Promise(resolve => setImmediate(resolve));
  s.message({id:s.sent[1].id,ok:null});
  await new Promise(resolve => setImmediate(resolve));
  s.message({id:s.sent[2].id,err:'falló'});
  await assert.rejects(pending, e => e === 'falló');
  assert.equal(s.sent.length, 3);
});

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
  assert.deepEqual(progress, [0,262144,262145,262145]);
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
