const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
class Element {
  constructor() { this.handlers = {}; this.dataset = {}; this.value = ''; this.textContent = ''; this.hidden = false; this.disabled = false; const classes = new Set(); this.classList = {add: x => classes.add(x), remove: (...xs) => xs.forEach(x => classes.delete(x)), toggle: (x, on) => on ? classes.add(x) : classes.delete(x), contains: x => classes.has(x)}; }
  addEventListener(name, fn) { (this.handlers[name] ||= []).push(fn); }
  fire(name, event = {}) { event.preventDefault ||= () => { event.prevented = true; }; for (const fn of this.handlers[name] || []) fn(event); return event; }
  setPointerCapture(id) { (this.captured ||= new Set()).add(id); }
  hasPointerCapture(id) { return this.captured?.has(id) || false; }
  releasePointerCapture(id) { this.captured?.delete(id); }
  querySelector() { return new Element(); } setAttribute() {} replaceChildren() {}
}
(async () => {
  const dist = path.join(__dirname, '../dist');
  const html = fs.readFileSync(path.join(dist, 'index.html'), 'utf8');
  assert.match(html, /<button\b(?=[^>]*id="chat-mic")(?=[^>]*type="button")(?=[^>]*aria-label="Mantén pulsado para hablar")[^>]*>/);
  const ids = ['workspace','pairing','fingerprint','endpoint','chat-input','chat-send','chat-stop','chat-form','connection','chat-mic','voice-status'];
  const nodes = Object.fromEntries(ids.map(id => [id, new Element()]));
  const document = new Element(); document.getElementById = id => nodes[id]; document.documentElement = new Element();
  const calls = [], events = {}, rejections = [], gestures = [];
  const window = new Element(); window.SharedStyle=require('../dist/shared-style.js'); window.AvatarGesture=require('../dist/avatar-gesture.js'); window.Comic = Object.fromEntries(['init','addHistory','setCurrent','clearCurrent','resetConversation','setState','setTheme','relayout','refreshAsks'].map(name => [name, () => {}]));
  window.Comic.setState = state => gestures.push(state);
  window.__TAURI__ = {core:{invoke:async name => { calls.push(name); if (name === 'voice_listen_start' && rejections.length) return new Promise((resolve, reject) => rejections.shift()(reject)); if (name === 'bridge_snapshot') return {messages:[],pairing:{active:false},'conn-state':{state:'Conectado'}}; }},event:{listen:async (name, fn) => {events[name] = fn;}}};
  vm.runInNewContext(fs.readFileSync(path.join(dist, 'app.js'), 'utf8'), {window,document,localStorage:{getItem(){}},setTimeout,clearTimeout,console});
  await new Promise(resolve => setImmediate(resolve));
  const mic = nodes['chat-mic'], status = nodes['voice-status'];
  const voiceCalls = () => calls.filter(name => name.startsWith('voice_listen_'));
  mic.fire('pointerdown', {button:0, pointerId:99}); mic.fire('pointerup', {pointerId:99});
  assert.equal(gestures.at(-1),'thinking','voice submission begins thinking');
  events['voice-state']({payload:{state:'error',message:'falló'}}); assert.equal(gestures.at(-1),'idle');
  calls.length=0; events['voice-state']({payload:{state:'idle'}});
  let rejectFirst;
  rejections.push(reject => { rejectFirst = reject; });
  mic.fire('pointerdown', {button:0, pointerId:1}); mic.fire('pointerup', {pointerId:1});
  mic.fire('pointerdown', {button:0, pointerId:2});
  rejectFirst('Grabación cancelada.'); await new Promise(resolve => setImmediate(resolve));
  assert.equal(status.textContent, '');
  mic.fire('pointerup', {pointerId:2});
  assert.deepEqual(voiceCalls(), ['voice_listen_start','voice_listen_stop','voice_listen_start','voice_listen_stop']);
  calls.length = 0;
  rejections.push(reject => reject('Micrófono bloqueado'));
  mic.fire('pointerdown', {button:0, pointerId:1}); await new Promise(resolve => setImmediate(resolve));
  assert.equal(status.textContent, 'Micrófono bloqueado');
  mic.fire('pointerup', {pointerId:1});
  assert.deepEqual(voiceCalls(), ['voice_listen_start']);
  events['voice-state']({payload:{state:'idle'}}); calls.length = 0;
  mic.fire('pointerdown', {button:0, pointerId:1}); mic.fire('pointerdown', {button:0, pointerId:1}); mic.fire('pointerup', {pointerId:1}); mic.fire('pointerup', {pointerId:1});
  assert.deepEqual(voiceCalls(), ['voice_listen_start','voice_listen_stop']);
  mic.fire('pointerdown', {button:0, pointerId:1}); assert(mic.hasPointerCapture(1));
  mic.fire('pointerleave', {pointerId:1}); assert(mic.hasPointerCapture(1));
  mic.fire('pointerup', {pointerId:1}); assert(!mic.hasPointerCapture(1));
  mic.fire('pointerdown', {button:0, pointerId:1}); assert(mic.hasPointerCapture(1));
  mic.fire('pointercancel', {pointerId:1}); assert(!mic.hasPointerCapture(1));
  mic.fire('pointerdown', {button:0, pointerId:1}); window.fire('blur');
  assert(!mic.hasPointerCapture(1));
  assert.deepEqual(voiceCalls().slice(2), ['voice_listen_start','voice_listen_stop','voice_listen_start','voice_listen_cancel','voice_listen_start','voice_listen_cancel']);
  document.activeElement = nodes['chat-input'];
  document.fire('keydown', {key:' ', code:'Space', ctrlKey:false});
  document.fire('keydown', {key:' ', code:'Space', ctrlKey:true});
  document.fire('keydown', {key:' ', code:'Space', ctrlKey:true, repeat:true});
  document.fire('keyup', {key:'Control'}); document.fire('keyup', {key:' ', code:'Space'});
  document.fire('keydown', {key:' ', code:'Space', ctrlKey:true}); document.fire('keyup', {key:' ', code:'Space'});
  assert.deepEqual(voiceCalls().slice(8), ['voice_listen_start','voice_listen_stop','voice_listen_start','voice_listen_stop']);
  for (const [state, label] of [['listening','¡Te escucho!'],['transcribing','Transcribiendo…'],['speaking','Hablando…']]) { events['voice-state']({payload:{state}}); assert.equal(status.textContent,label); assert(mic.classList.contains('voice-'+state)); }
  for (const state of ['listening', 'speaking']) { events['voice-state']({payload:{state, message:'No se encontró el dispositivo seleccionado; uso el predeterminado.'}}); assert.equal(status.textContent, 'No se encontró el dispositivo seleccionado; uso el predeterminado.'); }
  mic.fire('pointerdown', {button:0, pointerId:1}); mic.fire('pointerup', {pointerId:1});
  assert.deepEqual(voiceCalls().slice(-2), ['voice_listen_start','voice_listen_stop']);
  events['voice-state']({payload:{state:'error',message:'output_stream: device lost'}}); assert.equal(status.textContent,'output_stream: device lost');
  events['voice-state']({payload:{state:'error',message:'Micrófono bloqueado'}}); assert.equal(status.textContent,'Micrófono bloqueado'); assert.equal(status.dataset.state,'error'); assert(mic.classList.contains('voice-idle'));
  events['voice-state']({payload:{state:'idle', message:'stray'}}); assert.equal(status.textContent,''); assert(mic.classList.contains('voice-idle'));
  events['voice-state']({payload:{state:'transcribing', message:'stray'}}); assert.equal(status.textContent,'Transcribiendo…');
  document.documentElement.classList.add('platform-mobile');
  calls.length = 0;
  mic.setPointerCapture(21); // Touch pointers may be implicitly captured by the browser.
  const down = mic.fire('pointerdown', {button:0, pointerId:21, pointerType:'touch'});
  assert(down.prevented); assert(mic.classList.contains('voice-held')); assert(!mic.hasPointerCapture(21));
  mic.fire('pointerleave', {pointerId:22, pointerType:'touch'}); assert(mic.classList.contains('voice-held'));
  mic.fire('pointerleave', {pointerId:21, pointerType:'touch'}); assert(!mic.classList.contains('voice-held'));
  mic.fire('pointerup', {pointerId:21, pointerType:'touch'});
  mic.fire('pointerdown', {button:0, pointerId:22, pointerType:'touch'}); mic.fire('pointerup', {pointerId:22, pointerType:'touch'});
  assert(!mic.classList.contains('voice-held'));
  mic.fire('pointerdown', {button:0, pointerId:23, pointerType:'touch'}); mic.fire('pointercancel', {pointerId:23, pointerType:'touch'});
  assert(!mic.classList.contains('voice-held'));
  assert.deepEqual(voiceCalls(), ['voice_listen_start','voice_listen_stop','voice_listen_start','voice_listen_stop','voice_listen_start','voice_listen_cancel']);
  rejections.push(reject => reject('Micrófono bloqueado'));
  mic.fire('pointerdown', {button:0, pointerId:24, pointerType:'touch'});
  await new Promise(resolve => setImmediate(resolve)); assert(!mic.classList.contains('voice-held'));
  assert(mic.fire('contextmenu').prevented); assert(mic.fire('selectstart').prevented);
  const css = fs.readFileSync(path.join(dist, 'app.css'), 'utf8');
  assert.match(css, /\.platform-mobile[^\n]*#chat-mic[^\n]*voice-held/);
  assert.match(css, /#chat-mic[^\n]*touch-action:none/);
  assert.match(css, /#chat-mic[^\n]*-webkit-touch-callout:none/);
  assert.match(css, /#chat-mic[^\n]*user-select:none/);
  console.log('voice push-to-talk and state rendering passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
