import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

function load() {
  const window = { novaPwa: {} };
  const document = { addEventListener() {} };
  vm.runInNewContext(readFileSync(new URL('../audio.js', import.meta.url), 'utf8'), {window, document, navigator: {}, Int16Array, Uint8Array, DataView, ArrayBuffer, Math, RangeError, setTimeout, clearTimeout});
  return window.novaPwa.audio;
}

function deferred() {
  let resolve, reject;
  const promise = new Promise((a, b) => { resolve = a; reject = b; });
  return {promise, resolve, reject};
}
function harness(options = {}) {
  const media = [], tracks = [], nodes = [], calls = [], sent = [], listeners = {}, contexts = [], timers = [], sources = [], done = [], buttons = [];
  class Context {
    constructor() { this.state = (options.suspended || (options.replacement && !contexts.length)) ? 'suspended' : 'running'; this.sampleRate = 16000; this.currentTime = 0; this.destination = {}; this.audioWorklet = {addModule: async () => {}}; contexts.push(this); }
    resume() { if (this.canResume) { this.state = 'running'; return Promise.resolve(); } return this.state !== 'running' ? new Promise(() => {}) : Promise.resolve(); }
    createBuffer(channels, size, rate) { const data = new Float32Array(size); return {duration: size / rate, getChannelData: () => data, copyToChannel: samples => data.set(samples)}; }
    createBufferSource() { const s = {connect() {}, start(at) { this.at = at; }, stop() { this.stopped = true; }, end() { this.onended?.(); }}; sources.push(s); return s; }
    createMediaStreamSource() { return {connect() {}, disconnect() {}}; }
    createGain() { return {gain: {value: 1}, connect() {}, disconnect() {}}; }
  }
  class Worklet {
    constructor() { this.port = {}; nodes.push(this); }
    connect() {} disconnect() {}
    emit(block) { this.port.onmessage?.({data: block}); }
  }
  const window = {novaPwa: {sendAudio: data => sent.push(new Uint8Array(data))}, AudioContext: Context, AudioWorkletNode: Worklet, __TAURI__: {core: {invoke: (cmd, args) => { done.push({cmd, id: args.id}); return Promise.resolve(); }}}};
  const navigator = {audioSession: {}, mediaDevices: {getUserMedia() { const d = deferred(); media.push(d); return d.promise; }}};
  const document = {visibilityState: 'visible', addEventListener(name, fn) { listeners[name] = fn; }, body: {appendChild(button) { buttons.push(button); }}, createElement() { return {addEventListener(name, fn) { this[name] = fn; }, remove() { this.removed = true; }}; }};
  const env = {window, navigator, document, AudioWorkletNode: Worklet, Int16Array, Float32Array, Uint8Array, DataView, ArrayBuffer, Math, RangeError, Promise, setTimeout: fn => { timers.push(fn); return timers.length; }, clearTimeout() {}};
  vm.runInNewContext(readFileSync(new URL('../audio.js', import.meta.url), 'utf8'), env);
  function grant(index) { const track = {stopped: 0, label: 'mic', stop() { this.stopped++; }}; tracks.push(track); media[index].resolve({getTracks: () => [track]}); return track; }
  const ids = [];
  function call(cmd) { calls.push(cmd); if (cmd === 'voice_listen_start') { const d = deferred(); ids.push(d); return d.promise; } return Promise.resolve(); }
  async function tick() { for (let i = 0; i < 12; i++) await Promise.resolve(); }
  return {voice: window.novaPwa.voice, window, navigator, document, listeners, media, tracks, nodes, calls, sent, ids, grant, call, tick, contexts, timers, sources, done, buttons};
}
const block = value => Float32Array.from({length: 640}, () => value);
async function prepared(h) { const start = h.voice.start(h.call); h.grant(h.media.length - 1); await h.tick(); return start; }
function allStopped(h) { assert.ok(h.tracks.every(t => t.stopped === 1)); }

test('capture sends frames then stops', async () => {
  const h = harness(); const start = prepared(h); await h.tick(); h.ids[0].resolve(123); await start;
  h.nodes[0].emit(block(0.5)); await h.voice.stop(h.call);
  assert.ok(h.sent.length); assert.equal(new DataView(h.sent[0].buffer).getUint32(1, true), 123);
  assert.equal(h.sent.reduce((n, b) => n + (b.length - 5) / 2, 0), 640);
  assert.deepEqual(h.calls, ['voice_listen_start', 'voice_listen_stop']); allStopped(h);
});
test('audio before id goes first', async () => {
  const h = harness(); const start = prepared(h); await h.tick(); h.nodes[0].emit(block(0.2)); h.ids[0].resolve(1); await start;
  h.nodes[0].emit(block(-0.2)); await h.voice.stop(h.call);
  assert.ok(h.sent.length >= 2); assert.ok(new DataView(h.sent[0].buffer).getInt16(5 + 200 * 2, true) > 0);
  assert.ok(new DataView(h.sent.at(-1).buffer).getInt16(5 + 200 * 2, true) < 0); allStopped(h);
});
test('stop and cancel before permission', async () => {
  for (const mode of ['stop', 'cancel']) { const h = harness(); const start = h.voice.start(h.call); await h.voice[mode](h.call); h.grant(0); await start; assert.equal(h.calls.length, 0); allStopped(h); }
});
test('stop before id sends retained audio then stops', async () => {
  const h = harness(); const start = prepared(h); await h.tick(); h.nodes[0].emit(block(0.3)); const stop = h.voice.stop(h.call);
  h.ids[0].resolve(8); await Promise.all([start, stop]); assert.ok(h.sent.length); assert.deepEqual(h.calls, ['voice_listen_start', 'voice_listen_stop']); allStopped(h);
});
test('cancel before id discards retained audio', async () => {
  const h = harness(); const start = prepared(h); await h.tick(); h.nodes[0].emit(block(0.3)); const cancel = h.voice.cancel(h.call);
  h.ids[0].resolve(8); await Promise.all([start, cancel]); assert.equal(h.sent.length, 0); assert.deepEqual(h.calls, ['voice_listen_start', 'voice_listen_cancel']); allStopped(h);
});
test('double start cancels first capture', async () => {
  const h = harness(); const first = prepared(h); await h.tick(); h.ids[0].resolve(1); await first;
  const second = prepared(h); await h.tick(); assert.equal(h.tracks[0].stopped, 1); h.ids[1].resolve(2); await second;
  await h.voice.cancel(h.call); assert.deepEqual(h.calls, ['voice_listen_start', 'voice_listen_cancel', 'voice_listen_start', 'voice_listen_cancel']); allStopped(h);
});

test('microphone and core errors preserve the prescribed messages', async () => {
  for (const [name, text] of [['NotAllowedError', 'Permite el micrófono en Ajustes de Safari para hablar con Nova.'], ['NotFoundError', 'No se encontró ningún micrófono.'], ['OtherError', 'No se pudo abrir el micrófono.']]) {
    const h = harness(); const start = h.voice.start(h.call); h.media[0].reject({name}); await assert.rejects(start, e => e === text); allStopped(h);
  }
  const h = harness(); const start = prepared(h); await h.tick(); h.ids[0].reject('rechazado'); await assert.rejects(start, e => e === 'rechazado'); allStopped(h);
});
test('track ending and page hiding cancel', async () => {
  for (const event of ['track', 'hidden']) { const h = harness(); const start = prepared(h); await h.tick(); h.ids[0].resolve(1); await start;
    if (event === 'track') h.tracks[0].onended(); else { h.document.visibilityState = 'hidden'; h.listeners.visibilitychange(); }
    await h.tick(); assert.deepEqual(h.calls, ['voice_listen_start', 'voice_listen_cancel']); allStopped(h); }
});
test('reset releases without core cancellation, including pending id', async () => {
  const h = harness(); const start = prepared(h); await h.tick(); h.voice.reset(); h.ids[0].resolve(1); await start;
  assert.deepEqual(h.calls, ['voice_listen_start']); allStopped(h);
});
test('late permission for old capture leaves new capture untouched', async () => {
  const h = harness(); const old = h.voice.start(h.call); const next = h.voice.start(h.call); h.grant(1); await h.tick(); h.ids[0].resolve(2); await next;
  h.grant(0); await old; assert.equal(h.tracks[0].stopped, 0); await h.voice.cancel(h.call); allStopped(h);
});
test('context failure tries one replacement', async () => {
  const h = harness({suspended: true}); const start = h.voice.start(h.call); h.grant(0); await h.tick(); h.timers.shift()(); await h.tick(); h.timers.shift()();
  await assert.rejects(start, e => e === 'No se pudo abrir el micrófono.'); assert.equal(h.contexts.length, 2); allStopped(h);
});
test('getUserMedia is invoked synchronously', async () => {
  const h = harness(); const start = h.voice.start(h.call); assert.equal(h.media.length, 1); await h.voice.cancel(h.call); h.grant(0); await start; allStopped(h);
});
test('microphone diagnostic measures two seconds and refuses during capture', async () => {
  const h = harness(); const start = h.voice.start(h.call);
  await assert.rejects(h.window.novaPwa.testMicrophone(), e => e === 'Termina de hablar antes de probar el micrófono.');
  await h.voice.cancel(h.call); h.grant(0); await start;
  const diagnostic = h.window.novaPwa.testMicrophone(); h.grant(1); await h.tick(); h.nodes[0].emit(block(0.5)); h.timers.shift()();
  const result = await diagnostic; assert.equal(result.peak, 0.5); assert.equal(result.sample_rate, 16000); assert.equal(result.result, 'ok'); assert.equal(result.input_device, 'mic'); allStopped(h);
});

function message(id, kind, value, last = false) {
  const size = kind === 0 ? 10 : kind === 1 ? 7 + value.length * 2 : 7;
  const bytes = new ArrayBuffer(size), view = new DataView(bytes); view.setUint8(0, 2); view.setUint32(1, id, true); view.setUint8(5, kind);
  if (kind === 0) view.setUint32(6, value, true);
  else if (kind === 1) { value.forEach((v, i) => view.setInt16(6 + i * 2, v, true)); view.setUint8(size - 1, +last); }
  else view.setUint8(6, +value);
  return bytes;
}
const playStart = (h, id = 1, rate = 16000) => h.window.novaPwa.onAudio(message(id, 0, rate));
const playPcm = (h, id = 1, last = false) => h.window.novaPwa.onAudio(message(id, 1, Array(160).fill(1000), last));
const playEnd = (h, id = 1, cancelled = false) => h.window.novaPwa.onAudio(message(id, 2, cancelled));

test('playback schedules adjacent frames and reports exactly once', async () => {
  const h = harness(); playStart(h); await h.tick(); playPcm(h); playPcm(h); playPcm(h, 1, true);
  assert.equal(h.sources.length, 3); assert.equal(h.sources[0].at, 0.08); assert.equal(h.sources[1].at, 0.09); assert.equal(h.sources[2].at, 0.09999999999999999);
  h.sources.forEach(s => s.end()); await h.tick(); assert.deepEqual(h.done, [{cmd:'voice_play_done', id:1}]);
});
test('playback reestablishes lead after a gap', async () => {
  const h = harness(); playStart(h); await h.tick(); playPcm(h); h.contexts[0].currentTime = 2; playPcm(h, 1, true);
  assert.equal(h.sources[1].at, 2.08); h.sources.forEach(s => s.end()); assert.equal(h.done.length, 1);
});
test('end, both end markers and empty answers report once', async () => {
  for (const mode of ['end', 'both', 'empty']) { const h = harness(); playStart(h); await h.tick(); if (mode !== 'empty') playPcm(h, 1, mode === 'both'); playEnd(h); h.sources.forEach(s => s.end()); await h.tick(); assert.equal(h.done.length, 1); }
});
test('cancelled playback stops sources without reporting', async () => {
  const h = harness(); playStart(h); await h.tick(); playPcm(h); playEnd(h, 1, true); assert.equal(h.sources[0].stopped, true); h.sources[0].end(); assert.equal(h.done.length, 0);
});
test('new start stops old playback and ignores stale pcm', async () => {
  const h = harness(); playStart(h); await h.tick(); playPcm(h); playStart(h, 2); await h.tick(); assert.equal(h.sources[0].stopped, true); playPcm(h, 1, true); assert.equal(h.sources.length, 1); playPcm(h, 2, true); h.sources[1].end(); assert.deepEqual(h.done, [{cmd:'voice_play_done', id:2}]);
});
test('replacement context or listen button after resume timeouts', async () => {
  const h = harness({replacement:true}); playStart(h); await h.tick(); h.timers.shift()(); await h.tick(); playPcm(h, 1, true); assert.equal(h.contexts.length, 2); assert.equal(h.sources.length, 1); h.sources[0].end(); assert.equal(h.done.length, 1);
  const b = harness({suspended:true}); playStart(b); playPcm(b, 1, true); await b.tick(); b.timers.shift()(); await b.tick(); b.timers.shift()(); await b.tick(); assert.equal(b.contexts.length, 2); assert.equal(b.buttons[0].textContent, 'Escuchar'); b.contexts[1].canResume = true; b.buttons[0].click(); await b.tick(); assert.equal(b.buttons[0].removed, true); b.sources[0].end(); assert.equal(b.done.length, 1);
});

test('a newer answer removes a waiting button', async () => {
  const h = harness({suspended:true}); playStart(h); playPcm(h, 1, true); await h.tick(); h.timers.shift()(); await h.tick(); h.timers.shift()(); await h.tick();
  const old = h.buttons[0]; playStart(h, 2); assert.equal(old.removed, true); old.click(); assert.equal(h.done.length, 0); h.voice.reset();
});
test('interruption resumes or shows a button', async () => {
  const h = harness(); playStart(h); await h.tick(); h.contexts[0].state = 'interrupted'; h.contexts[0].canResume = true; h.contexts[0].onstatechange(); await h.tick(); playPcm(h, 1, true); assert.equal(h.sources.length, 1); h.sources[0].end(); assert.equal(h.done.length, 1);
  const options = {}, b = harness(options); playStart(b); await b.tick(); playPcm(b, 1, true); options.suspended = true; b.contexts[0].state = 'interrupted'; b.contexts[0].onstatechange(); await b.tick(); b.timers.shift()(); await b.tick(); b.timers.shift()(); await b.tick();
  assert.equal(b.sources[0].stopped, true); assert.equal(b.buttons[0].textContent, 'Escuchar'); b.contexts[1].canResume = true; b.buttons[0].click(); await b.tick(); b.sources[1].end(); assert.equal(b.done.length, 1);
});
test('capture interrupts playback and switches audio session back', async () => {
  const h = harness(); playStart(h); await h.tick(); playPcm(h); const start = h.voice.start(h.call); assert.equal(h.sources[0].stopped, true); assert.equal(h.navigator.audioSession.type, 'play-and-record');
  h.grant(0); await h.tick(); h.ids[0].resolve(2); await start; await h.voice.cancel(h.call); assert.equal(h.navigator.audioSession.type, 'playback'); allStopped(h);
});
test('waiting audio is bounded to sixty seconds', async () => {
  const h = harness({suspended:true}); playStart(h, 1, 100); h.window.novaPwa.onAudio(message(1, 1, Array(7000).fill(100), true)); await h.tick(); h.timers.shift()(); await h.tick(); h.timers.shift()(); await h.tick();
  h.contexts[1].canResume = true; h.buttons[0].click(); await h.tick(); assert.equal(h.sources[0].buffer.duration, 60); h.sources[0].end(); assert.equal(h.done.length, 1);
});
test('touch unlocks only an idle audio context', async () => {
  const h = harness(); h.listeners.pointerdown(); await h.tick(); assert.equal(h.sources.length, 1); h.listeners.pointerdown(); assert.equal(h.sources.length, 1); assert.equal(h.sources[0].buffer.duration, 1 / 16000);
});
test('reset drops playback without reporting', async () => {
  const h = harness(); playStart(h); await h.tick(); playPcm(h); h.voice.reset(); assert.equal(h.sources[0].stopped, true); h.sources[0].end(); assert.equal(h.done.length, 0);
});
test('tone diagnostic produces 440 Hz, handles blocked audio and refuses capture', async () => {
  const h = harness(); const d = await h.window.novaPwa.testTone(); assert.equal(d.platform, 'pwa'); assert.equal(d.result, 'ok'); assert.equal(h.sources[0].buffer.duration, 0.4);
  const data = h.sources[0].buffer.getChannelData(0); assert.ok(data[9] > 0); assert.equal(data[0], 0);
  const start = h.voice.start(h.call); await assert.rejects(h.window.novaPwa.testTone(), e => e === 'Termina de hablar antes de probar el micrófono.'); await h.voice.cancel(h.call); h.grant(0); await start;
  const b = harness({suspended:true}); const tone = b.window.novaPwa.testTone(); await b.tick(); b.timers.shift()(); await b.tick(); b.timers.shift()(); await assert.rejects(tone, e => e === 'El teléfono no deja reproducir sonido. Toca la pantalla e inténtalo de nuevo.');
});

test('resampler preserves phase over arbitrary blocks', () => {
  const { Resampler } = load();
  for (const rate of [48000, 44100, 16000]) {
    const input = Float32Array.from({length: rate / 10}, (_, i) => Math.sin(i / 17));
    const expected = new Resampler(rate).process(input);
    const resampler = new Resampler(rate);
    const chunks = [];
    for (let i = 0; i < input.length;) {
      const size = (i * 13 % 97) + 1;
      chunks.push(...resampler.process(input.subarray(i, i + size)));
      i += size;
    }
    assert.equal(expected.length, 1600);
    assert.deepEqual(chunks, Array.from(expected));
  }
});

test('binary parser matches shared Rust audio frames', () => {
  const { parse } = load();
  const fixtures = JSON.parse(readFileSync(new URL('./audio-frames.json', import.meta.url), 'utf8'));
  for (const {name, bytes, frame} of fixtures) {
    const parsed = parse(Uint8Array.from(Buffer.from(bytes, 'hex')).buffer);
    assert.ok(parsed, name);
    const actual = {...parsed};
    if (actual.pcm) actual.pcm = Array.from(actual.pcm);
    assert.deepEqual(actual, frame, name);
  }
});

test('binary parser validates message shapes', () => {
  const { parse } = load();
  const parseBytes = bytes => parse(Uint8Array.from(bytes).buffer);
  assert.equal(parseBytes([]), null);
  assert.equal(parseBytes([2, 1, 0, 0, 0, 0]), null);
  assert.equal(parseBytes([2, 1, 0, 0, 0, 1, 0, 0]), null);
  assert.equal(parseBytes([2, 1, 0, 0, 0, 2, 2]), null);
  assert.equal(parseBytes([9, 1, 0, 0, 0, 2, 0]), null);
  assert.equal(parseBytes([2, 1, 0, 0, 0, 0, 128, 62, 0, 0]).rate, 16000);
  assert.equal(parseBytes([2, 1, 0, 0, 0, 1, 0, 128, 1]).last, true);
  assert.equal(parseBytes([2, 1, 0, 0, 0, 2, 1]).cancelled, true);
});
