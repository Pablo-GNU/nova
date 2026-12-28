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
    close() { this.closes = (this.closes || 0) + 1; if (options.closeError === 'throw') throw Error('close'); if (options.closeError === 'reject') return Promise.reject(Error('close')); this.state = 'closed'; return Promise.resolve(); }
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

test('failed worklet module can be retried on the same context', async () => {
  const h = harness(); const first = h.voice.start(h.call);
  let count = 0; h.contexts[0].audioWorklet.addModule = () => ++count === 1 ? Promise.reject(Error()) : Promise.resolve();
  h.grant(0); await assert.rejects(first); const second = prepared(h); await h.tick(); assert.equal(count, 2); h.ids[0].resolve(2); await second; await h.voice.cancel();
});
test('failed context is closed when replaced', async () => {
  const h = harness({replacement:true}); const start = h.voice.start(h.call);
  h.grant(0); await h.tick(); h.timers.shift()(); await h.tick();
  assert.equal(h.contexts[0].closes, 1); assert.equal(h.contexts[0].state, 'closed'); h.ids[0].resolve(1); await start; await h.voice.cancel();
});
test('completed playback samples do not consume the minute limit', async () => {
  const h = harness(); playStart(h, 1, 100); await h.tick();
  for (let i=0;i<5;i++) { h.window.novaPwa.onAudio(message(1,1,Array(6000).fill(100),i===4)); assert.equal(h.sources[i]?.buffer.duration,60); h.sources[i].end(); }
  assert.equal(h.done.length,1);
});
test('second capture waits for pending first start and its cancel', async () => {
  const h=harness(); const first=prepared(h); await h.tick(); const second=prepared(h); await h.tick();
  assert.equal(h.media.length,2); assert.deepEqual(h.calls,['voice_listen_start']); h.ids[0].resolve(1); await first; await h.tick();
  assert.deepEqual(h.calls,['voice_listen_start','voice_listen_cancel','voice_listen_start']); h.ids[1].resolve(2); await second; await h.voice.cancel();
});
test('a hung start releases the next capture after five seconds and ignores a late id', async () => {
  const h=harness(); const first=prepared(h); await h.tick(); const second=prepared(h); await h.tick();
  assert.equal(h.ids.length,1); h.timers.shift()(); await h.tick();
  assert.equal(h.ids.length,2); h.ids[1].resolve(2); await second;
  h.ids[0].resolve(1); await first; await h.tick();
  assert.deepEqual(h.calls,['voice_listen_start','voice_listen_start']);
  await h.voice.cancel(); allStopped(h);
});
test('late timed-out start is cancelled when the newer start is rejected', async () => {
  const h=harness(); const first=prepared(h); await h.tick(); const second=prepared(h); await h.tick();
  h.timers.shift()(); await h.tick(); h.ids[1].reject('Ya hay una grabación en curso.');
  await assert.rejects(second, e => e === 'Ya hay una grabación en curso.');
  h.ids[0].resolve(1); await first;
  assert.deepEqual(h.calls,['voice_listen_start','voice_listen_start','voice_listen_cancel']);
});
test('replaced context remains open until all playback sources finish', async () => {
  const h=harness(); playStart(h); await h.tick(); playPcm(h); playPcm(h,1,true);
  h.contexts[0].state='suspended'; const tone=h.window.novaPwa.testTone(); await h.tick(); h.timers.shift()(); await tone;
  assert.equal(h.contexts[0].closes || 0,0); h.sources[0].end(); assert.equal(h.contexts[0].closes || 0,0);
  h.sources[1].end(); assert.equal(h.contexts[0].closes,1); assert.equal(h.contexts[1].closes || 0,0);
});
test('replaced context remains open while capture uses it', async () => {
  const h=harness(); const capture=prepared(h); await h.tick(); h.ids[0].resolve(1); await capture;
  h.contexts[0].state='suspended'; playStart(h); await h.tick(); h.timers.shift()(); await h.tick();
  assert.equal(h.contexts[0].closes || 0,0); await h.voice.cancel(); assert.equal(h.contexts[0].closes,1); h.voice.reset();
});
test('close errors are ignored during replacement', async () => {
  for (const closeError of ['throw','reject']) { const h=harness({replacement:true,closeError}); const capture=h.voice.start(h.call); h.grant(0); await h.tick(); h.timers.shift()(); await h.tick(); assert.equal(h.contexts[0].closes,1); h.ids[0].resolve(1); await capture; await h.voice.cancel(); }
});
test('ten unused interrupted contexts are retired', async () => {
  const h=harness(); await h.window.novaPwa.testTone(); h.sources[0].end();
  for (let i=0;i<10;i++) { h.contexts[i].state='suspended'; const tone=h.window.novaPwa.testTone(); await h.tick(); h.timers.shift()(); await tone; h.sources[i+1].end(); }
  assert.equal(h.contexts.length,11); assert.equal(h.contexts.filter(c=>c.state!=='closed').length,1); assert.ok(h.contexts.slice(0,-1).every(c=>c.closes===1));
});
test('reset frees captures waiting for an earlier start', async () => {
  const h=harness(); const first=prepared(h); await h.tick(); const second=prepared(h); await h.tick(); h.voice.reset();
  const third=prepared(h); await h.tick(); assert.equal(h.ids.length,2); h.ids[1].resolve(3); await third; h.ids[0].resolve(1); await Promise.all([first,second]);
  assert.deepEqual(h.calls,['voice_listen_start','voice_listen_start']); await h.voice.cancel(); allStopped(h);
});
test('a rejected first start frees the next capture', async () => {
  const h=harness(); const first=prepared(h); await h.tick(); const second=prepared(h); await h.tick(); h.ids[0].reject('rejected'); await assert.rejects(first,e=>e==='rejected'); await h.tick();
  assert.equal(h.ids.length,2); h.ids[1].resolve(2); await second; await h.voice.cancel(); assert.deepEqual(h.calls,['voice_listen_start','voice_listen_start','voice_listen_cancel']); allStopped(h);
});
