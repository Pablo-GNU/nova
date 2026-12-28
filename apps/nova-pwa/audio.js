(function () {
  'use strict';

  // The causal windowed-sinc filter is the one tested on the iPhone spike.
  class Resampler {
    constructor(inputRate, outputRate = 16000) {
      if (!(inputRate > 0 && outputRate > 0)) throw new RangeError('Frecuencia inválida');
      this.inputRate = inputRate; this.outputRate = outputRate;
      this.samples = []; this.offset = 0; this.received = 0; this.next = 0;
      this.radius = 32; this.cutoff = Math.min(1, outputRate / inputRate) * 0.9;
    }
    process(block) {
      for (const sample of block) this.samples.push(sample);
      this.received += block.length;
      const result = [];
      while (this.next * this.inputRate / this.outputRate < this.received) {
        const center = this.next * this.inputRate / this.outputRate - this.radius;
        const first = Math.ceil(center - this.radius), last = Math.floor(center + this.radius);
        let sum = 0, weight = 0;
        for (let i = first; i <= last; i++) {
          const x = i - center;
          const sinc = x === 0 ? this.cutoff : Math.sin(Math.PI * this.cutoff * x) / (Math.PI * x);
          const window = 0.5 + 0.5 * Math.cos(Math.PI * x / this.radius);
          const w = sinc * window;
          weight += w;
          if (i >= 0 && i < this.received) sum += (this.samples[i - this.offset] || 0) * w;
        }
        const value = Math.max(-1, Math.min(1, sum / weight));
        result.push(Math.round(value < 0 ? value * 32768 : value * 32767));
        this.next++;
      }
      const keep = Math.max(0, Math.floor(this.next * this.inputRate / this.outputRate) - 2 * this.radius - 1);
      const drop = Math.min(this.samples.length, Math.max(0, keep - this.offset));
      this.samples.splice(0, drop); this.offset += drop;
      return Int16Array.from(result);
    }
  }

  function parse(buffer) {
    if (!(buffer instanceof ArrayBuffer) || buffer.byteLength < 6) return null;
    const view = new DataView(buffer);
    if (view.getUint8(0) !== 2) return null;
    const id = view.getUint32(1, true), kind = view.getUint8(5);
    if (kind === 0 && buffer.byteLength === 10) {
      const rate = view.getUint32(6, true);
      return rate ? { id, kind: 'start', rate } : null;
    }
    if (kind === 1 && buffer.byteLength >= 7 && (buffer.byteLength - 7) % 2 === 0) {
      const last = view.getUint8(buffer.byteLength - 1);
      if (last > 1) return null;
      const pcm = new Int16Array((buffer.byteLength - 7) / 2);
      for (let i = 0; i < pcm.length; i++) pcm[i] = view.getInt16(6 + i * 2, true);
      return { id, kind: 'pcm', pcm, last: !!last };
    }
    if (kind === 2 && buffer.byteLength === 7 && view.getUint8(6) <= 1)
      return { id, kind: 'end', cancelled: !!view.getUint8(6) };
    return null;
  }

  function frame(id, pcm) {
    const buffer = new ArrayBuffer(5 + pcm.length * 2), view = new DataView(buffer);
    view.setUint8(0, 1); view.setUint32(1, id, true);
    for (let i = 0; i < pcm.length; i++) view.setInt16(5 + i * 2, pcm[i], true);
    return buffer;
  }

  let context = null, current = null, token = 0, diagnostic = null;
  const modules = new WeakMap(), captures = new Set(), users = new Map(), retired = new WeakSet();
  let startGate = Promise.resolve(), gateOwner = null, latestStart = 0, newestStarted = 0;
  const pendingStarts = new Map();
  function hold(ctx) { users.set(ctx, (users.get(ctx) || 0) + 1); }
  function letGo(ctx) {
    const n = (users.get(ctx) || 1) - 1;
    if (n > 0) users.set(ctx, n);
    else { users.delete(ctx); retire(ctx); }
  }
  function retire(ctx) {
    if (!ctx || ctx === context || users.has(ctx) || ctx.state === 'closed' || retired.has(ctx)) return;
    retired.add(ctx);
    try { Promise.resolve(ctx.close()).catch(() => {}); } catch (_) { /* Closing is best effort. */ }
  }
  function replaceContext(ctx) { if (context === ctx) { context = null; retire(ctx); } }
  function holdFor(owner, ctx) {
    if (owner.held === ctx) return;
    if (owner.held) letGo(owner.held);
    owner.held = ctx;
    if (ctx) hold(ctx);
  }
  function loadModule(ctx) {
    let module = modules.get(ctx);
    if (!module) {
      module = Promise.resolve(ctx.audioWorklet.addModule('/audio-worklet.js')).catch(error => { modules.delete(ctx); throw error; });
      modules.set(ctx, module);
    }
    return module;
  }
  const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
  function ensureContext() {
    if (!context || context.state === 'closed') {
      const old = context;
      context = new (window.AudioContext || window.webkitAudioContext)();
      retire(old);
      const ctx = context;
      ctx.onstatechange = () => {
        if (context === ctx && playing && (ctx.state === 'interrupted' || ctx.state === 'suspended')) void readyPlayback(playing);
      };
    }
    return context;
  }
  async function running(ctx) {
    if (ctx.state === 'running') return true;
    try { await Promise.race([Promise.resolve(ctx.resume()).catch(() => {}), delay(1000)]); } catch (_) { /* Try a replacement context. */ }
    return ctx.state === 'running';
  }
  function errorText(error) {
    if (error?.name === 'NotAllowedError') return 'Permite el micrófono en Ajustes de Safari para hablar con Nova.';
    if (error?.name === 'NotFoundError') return 'No se encontró ningún micrófono.';
    return 'No se pudo abrir el micrófono.';
  }
  function release(cap) {
    for (const track of cap.tracks.splice(0)) { track.onended = null; track.stop(); }
    for (const node of cap.nodes.splice(0)) { if (node.port) node.port.onmessage = null; node.disconnect(); }
    holdFor(cap, null);
  }
  function clear(cap) {
    if (current === cap) { current = null; try { if (navigator.audioSession) navigator.audioSession.type = 'playback'; } catch (_) {} }
  }
  function drop(cap) { cap.ended = true; release(cap); clear(cap); captures.delete(cap); if (cap.unlock) cap.unlock(); }
  function start(call) {
    dropPlayback(playing);
    if (current) void finish(current, 'cancel').catch(() => {});
    if (diagnostic) { drop(diagnostic); diagnostic = null; }
    const cap = current = {token: ++token, call, id: null, kept: [], keptSamples: 0, tracks: [], nodes: [], released: null, ended: false};
    captures.add(cap);
    try {
      if (navigator.audioSession) navigator.audioSession.type = 'play-and-record';
      const ctx = ensureContext(); const resumed = running(ctx);
      const media = navigator.mediaDevices.getUserMedia({audio:{channelCount:1, echoCancellation:true, noiseSuppression:true, autoGainControl:true}, video:false});
      return begin(cap, media, resumed, ctx);
    } catch (e) { drop(cap); return Promise.reject(errorText(e)); }
  }
  async function begin(cap, media, resumed, ctx) {
    let stream;
    try { stream = await media; } catch (e) { drop(cap); if (!cap.released) throw errorText(e); return; }
    cap.tracks = stream.getTracks();
    if (cap.ended || cap.released) { drop(cap); return; }
    try {
      if (!await resumed || ctx.state !== 'running') {
        replaceContext(ctx);
        ctx = ensureContext();
        if (playing) void readyPlayback(playing);
        if (!await running(ctx)) throw new Error('context');
      }
      if (cap.ended || cap.released) { drop(cap); return; }
      await loadModule(ctx);
      if (cap.ended || cap.released) { drop(cap); return; }
      cap.resampler = new Resampler(ctx.sampleRate);
      holdFor(cap, ctx);
      const source = ctx.createMediaStreamSource(stream), node = new (window.AudioWorkletNode || AudioWorkletNode)(ctx, 'capture-processor'), gain = ctx.createGain();
      cap.nodes.push(source, node, gain); gain.gain.value = 0;
      node.port.onmessage = event => push(cap, event.data);
      source.connect(node); node.connect(gain); gain.connect(ctx.destination);
      for (const track of cap.tracks) track.onended = () => { void finish(cap, 'cancel').catch(() => {}); };
    } catch (e) { drop(cap); throw errorText(e); }
    const previous = startGate, owner = gateOwner;
    const finished = new Promise(resolve => { cap.unlock = resolve; });
    startGate = previous.then(() => finished);
    gateOwner = cap;
    let timeout;
    if (owner && !owner.ended) timeout = setTimeout(() => {
      owner.timedOut = true; drop(owner);
    }, 5000);
    await previous;
    if (timeout !== undefined) clearTimeout(timeout);
    if (cap.ended || cap.released) { drop(cap); return; }
    const serial = ++latestStart;
    let id;
    try {
      const pending = Promise.resolve(cap.call('voice_listen_start'));
      pendingStarts.set(serial, pending);
      try { id = await pending; newestStarted = Math.max(newestStarted, serial); }
      finally { pendingStarts.delete(serial); }
    } catch (e) { drop(cap); throw e; }
    cap.id = id;
    if (cap.ended) {
      if (cap.timedOut) {
        let newer;
        while ((newer = [...pendingStarts].filter(([n]) => n > serial)).length) {
          await Promise.allSettled(newer.map(([, pending]) => pending));
        }
        if (newestStarted === serial) await cap.call('voice_listen_cancel');
      }
      return;
    }
    if (cap.released === 'cancel') cap.kept = [];
    else flush(cap, !!cap.released);
    if (cap.released) await end(cap);
  }
  function flush(cap, final) {
    while (cap.kept.length >= 640 || (final && cap.kept.length)) {
      const samples = cap.kept.splice(0, Math.min(640, cap.kept.length));
      try { window.novaPwa.sendAudio(frame(cap.id, samples)); }
      catch (_) { cap.released = 'cancel'; cap.kept = []; release(cap); break; }
    }
  }
  function push(cap, block) {
    if (cap.ended || cap.released) return;
    const samples = cap.resampler.process(block);
    cap.recorded = cap.recorded || samples.length > 0;
    for (const sample of samples) cap.kept.push(sample);
    if (cap.id === null && cap.kept.length > 32000) cap.kept.splice(0, cap.kept.length - 32000);
    if (cap.id !== null) {
      flush(cap, false);
      if (cap.released) void end(cap).catch(() => {});
    }
  }
  function end(cap) {
    if (cap.ending) return cap.ending;
    cap.ended = true; release(cap); clear(cap); captures.delete(cap);
    if (cap.released === 'stop') flush(cap, true);
    const command = cap.released === 'stop' && cap.recorded ? 'voice_listen_stop' : 'voice_listen_cancel';
    cap.kept = [];
    cap.ending = Promise.resolve().then(() => {
      try { return cap.call(command); }
      finally { if (cap.unlock) cap.unlock(); }
    });
    return cap.ending;
  }
  function finish(cap, mode) {
    if (cap.released || cap.ended) return cap.ending || Promise.resolve();
    cap.released = mode; release(cap); clear(cap);
    if (mode === 'cancel') cap.kept = [];
    if (cap.id !== null) return end(cap);
    // The start promise owns completion while permission or the core id is pending.
    return Promise.resolve();
  }
  function stop() { return current ? finish(current, 'stop') : Promise.resolve(); }
  function cancel() { return current ? finish(current, 'cancel') : Promise.resolve(); }
  function reset() { for (const cap of captures) drop(cap); startGate = Promise.resolve(); gateOwner = null; if (diagnostic) drop(diagnostic); dropPlayback(playing); }
  async function testMicrophone() {
    if (current || diagnostic) throw 'Termina de hablar antes de probar el micrófono.';
    const cap = diagnostic = {tracks: [], nodes: [], ended: false};
    try {
      if (navigator.audioSession) navigator.audioSession.type = 'play-and-record';
      let ctx = ensureContext();
      const resumed = running(ctx);
      const media = navigator.mediaDevices.getUserMedia({audio:{channelCount:1, echoCancellation:true, noiseSuppression:true, autoGainControl:true}, video:false});
      const stream = await media;
      cap.tracks = stream.getTracks();
      if (cap.ended) throw new Error('cancelled');
      if (!await resumed || ctx.state !== 'running') {
        replaceContext(ctx);
        ctx = ensureContext();
        if (playing) void readyPlayback(playing);
        if (!await running(ctx)) throw new Error('context');
      }
      if (cap.ended) throw new Error('cancelled');
      await loadModule(ctx);
      if (cap.ended) throw new Error('cancelled');
      holdFor(cap, ctx);
      const source = ctx.createMediaStreamSource(stream), node = new (window.AudioWorkletNode || AudioWorkletNode)(ctx, 'capture-processor'), gain = ctx.createGain();
      cap.nodes.push(source, node, gain); gain.gain.value = 0;
      let peak = 0;
      node.port.onmessage = event => { for (const sample of event.data) peak = Math.max(peak, Math.abs(sample)); };
      source.connect(node); node.connect(gain); gain.connect(ctx.destination);
      await delay(2000);
      if (cap.ended) throw new Error('cancelled');
      return {input_device: cap.tracks[0]?.label || 'Micrófono', sample_rate: ctx.sampleRate, channels: 1, sample_format: 'f32', peak: Math.round(peak * 1000) / 1000, result: peak > 0.001 ? 'ok' : 'silencio'};
    } catch (e) { throw errorText(e); }
    finally { drop(cap); if (diagnostic === cap) { diagnostic = null; try { if (navigator.audioSession && !current) navigator.audioSession.type = 'playback'; } catch (_) {} } }
  }
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden' && current) void finish(current, 'cancel').catch(() => {});
    else if (document.visibilityState === 'visible' && playing) void readyPlayback(playing);
  });
  let playing = null;
  function makePlayback(id, rate) { return {id, rate, queue: [], samples: 0, next: 0, sources: new Set(), last: false, reported: false, waiting: null}; }
  function movePlayback(p) {
    const pending = [];
    for (const source of p.sources) { pending.push(source.novaSamples); source.onended = null; try { source.stop(); } catch (_) {} }
    p.sources.clear(); p.queue = pending.concat(p.queue); p.next = 0; p.ctx = null; holdFor(p, null);
  }
  async function readyPlayback(p) {
    const generation = p.generation = (p.generation || 0) + 1;
    try {
      if (!current && !diagnostic && navigator.audioSession) navigator.audioSession.type = 'playback';
      let ctx = ensureContext();
      if (p.ctx && p.ctx !== ctx) movePlayback(p);
      let ok = await running(ctx);
      if (playing !== p || p.generation !== generation) return;
      if (!ok) {
        if (p.ctx === ctx) movePlayback(p);
        replaceContext(ctx);
        ctx = ensureContext(); ok = await running(ctx);
        if (playing !== p || p.generation !== generation) return;
      }
      if (ok) { if (p.button) { p.button.remove(); p.button = null; } p.waiting = null; p.ctx = ctx; if (!p.sources.size) holdFor(p, null); pumpPlayback(p); }
      else buttonPlayback(p, ctx);
    } catch (_) { if (playing === p && p.generation === generation) buttonPlayback(p); }
  }
  function addPlayback(p, samples) {
    const length = Math.min(samples.length, Math.max(0, p.rate * 60 - p.samples));
    if (length) {
      const data = new Float32Array(length);
      for (let i = 0; i < length; i++) data[i] = samples[i] / 32768;
      p.samples += length; p.queue.push(data);
    }
    if (p.ctx && p.ctx === context && p.ctx.state === 'running' && !p.waiting) pumpPlayback(p);
  }
  function pumpPlayback(p) {
    if (playing !== p || !p.ctx || p.ctx.state !== 'running') return;
    const ctx = p.ctx;
    while (p.queue.length) {
      const samples = p.queue.shift(), buffer = ctx.createBuffer(1, samples.length, p.rate);
      buffer.getChannelData(0).set(samples);
      const source = ctx.createBufferSource(); source.buffer = buffer; source.novaSamples = samples; source.connect(ctx.destination);
      holdFor(p, ctx);
      const at = Math.max(p.next, ctx.currentTime + (p.next <= ctx.currentTime ? 0.08 : 0));
      p.next = at + buffer.duration; p.sources.add(source);
      source.onended = () => { if (p.sources.delete(source)) p.samples -= samples.length; if (!p.sources.size && !p.waiting) holdFor(p, null); donePlayback(p); };
      source.start(at);
    }
    donePlayback(p);
  }
  function donePlayback(p) {
    if (playing !== p || !p.last || p.queue.length || p.sources.size || p.reported) return;
    p.reported = true; playing = null;
    if (p.button) p.button.remove();
    holdFor(p, null);
    try { Promise.resolve(window.__TAURI__.core.invoke('voice_play_done', {id:p.id})).catch(() => {}); } catch (_) {}
  }
  function dropPlayback(p) {
    if (!p) return;
    if (playing === p) playing = null;
    p.generation = (p.generation || 0) + 1;
    if (p.button) p.button.remove();
    for (const source of p.sources) { source.onended = null; try { source.stop(); } catch (_) {} }
    p.sources.clear(); p.queue = []; holdFor(p, null);
  }
  function buttonPlayback(p, ctx = context) {
    if (playing !== p || p.button) return;
    p.waiting = 'button'; p.ctx = null;
    if (ctx) holdFor(p, ctx);
    const button = p.button = document.createElement('button');
    button.className = 'nova-pwa-listen'; button.textContent = 'Escuchar';
    button.addEventListener('click', () => {
      if (playing !== p) return;
      const ctx = ensureContext();
      const resumed = running(ctx);
      void resumed.then(ok => {
        if (playing !== p || !ok) return;
        button.remove(); p.button = null; p.waiting = null; p.ctx = ctx; holdFor(p, null); pumpPlayback(p);
      });
    });
    document.body.appendChild(button);
  }
  function onAudio(data) {
    const m = parse(data); if (!m) return;
    if (m.kind === 'start') { dropPlayback(playing); playing = makePlayback(m.id, m.rate); void readyPlayback(playing); }
    else if (!playing || playing.id !== m.id) return;
    else if (m.kind === 'pcm') { addPlayback(playing, m.pcm); if (m.last) { playing.last = true; donePlayback(playing); } }
    else if (m.cancelled) dropPlayback(playing); else { playing.last = true; donePlayback(playing); }
  }
  document.addEventListener('pointerdown', () => {
    if (context && context.state === 'running') return;
    try {
      const ctx = ensureContext();
      void running(ctx);
      const source = ctx.createBufferSource(); source.buffer = ctx.createBuffer(1, 1, ctx.sampleRate);
      source.connect(ctx.destination); source.start();
    } catch (_) { /* A later touch can try again. */ }
  }, {capture:true, passive:true});
  async function testTone() {
    if (current || diagnostic) throw 'Termina de hablar antes de probar el micrófono.';
    const failure = 'El teléfono no deja reproducir sonido. Toca la pantalla e inténtalo de nuevo.';
    try {
      if (navigator.audioSession) navigator.audioSession.type = 'playback';
      let ctx = ensureContext();
      if (!await running(ctx)) {
        replaceContext(ctx);
        ctx = ensureContext();
        if (!await running(ctx)) throw new Error('context');
      }
      const length = Math.round(ctx.sampleRate * 0.4), buffer = ctx.createBuffer(1, length, ctx.sampleRate), data = buffer.getChannelData(0);
      for (let i = 0; i < length; i++) {
        const fade = Math.min(1, i / (ctx.sampleRate * 0.01), (length - 1 - i) / (ctx.sampleRate * 0.01));
        data[i] = 0.25 * fade * Math.sin(2 * Math.PI * 440 * i / ctx.sampleRate);
      }
      const source = ctx.createBufferSource(); source.buffer = buffer; source.connect(ctx.destination);
      hold(ctx);
      source.onended = () => { source.onended = null; letGo(ctx); };
      try { source.start(); } catch (error) { source.onended = null; letGo(ctx); throw error; }
      return {platform:'pwa', output_device:'Predeterminado', sample_rate:ctx.sampleRate, channels:1, sample_format:'f32', session:'playback', first_output_ms:null, prefill_ms:null, result:'ok'};
    } catch (_) { throw failure; }
  }
  window.novaPwa = window.novaPwa || {};
  window.novaPwa.testTone = testTone;
  window.novaPwa.onAudio = onAudio;
  window.novaPwa.audio = { Resampler, parse, frame };
  window.novaPwa.voice = { start, stop, cancel, reset };
  window.novaPwa.testMicrophone = testMicrophone;
})();
