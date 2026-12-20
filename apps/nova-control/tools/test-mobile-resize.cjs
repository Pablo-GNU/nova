const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const dist = path.join(__dirname, '../dist');
const css = fs.readFileSync(path.join(dist, 'app.css'), 'utf8');
function rule(selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = css.match(new RegExp(escaped + '\\{([^}]*)\\}'));
  assert.ok(match, `missing ${selector}`);
  return match[1];
}
assert.match(rule('.platform-mobile .frame .stage .nova-line'), /max-height:calc\(var\(--mobile-viewport-height,\s*100vh\)\s*\*\s*\.4\)/);
assert.match(rule('.platform-mobile .nova-line>span'), /overflow-y:auto/);
assert.match(rule('.platform-mobile .stage'), /grid-template-rows:auto auto minmax\(24px,auto\) auto/);
assert.match(rule('.platform-mobile .voice-status'), /position:static.*grid-row:3.*white-space:nowrap/);
assert.match(rule('.platform-mobile .voice-status:not(\[data-state="error"\])'), /padding:0;border:0.*overflow:hidden/);
assert.match(rule('.platform-mobile .voice-status\[data-state="error"\]'), /white-space:normal/);
assert.match(rule('.platform-mobile .frame .composer'), /grid-row:4/);
async function run(platform) {
  const observers = [], timers = [], frames = [], classes = new Set();
  function node(extra = {}) { const events = {}; return Object.assign({events, addEventListener(name, fn) { (events[name] ||= []).push(fn); }, emit(name, event = {}) { for (const fn of events[name] || []) fn(event); }}, extra); }
  const root = {classList:{toggle(name, on) { on ? classes.add(name) : classes.delete(name); }}, style:{setProperty() {}}};
  const history = node({scrollTop:400, scrollHeight:1000, clientHeight:600});
  const bubble = node();
  const status = node({textContent:'', dataset:{}}), toast = node();
  const stage = node({querySelector() {return bubble;}, appendChild(n) {assert.equal(n, status); this.moved = true;}});
  const nodes = {'.history-scroll':history, '.stage':stage, '#voice-status':status, '#toast':toast};
  class ResizeObserver { constructor(fn) {this.fn = fn; this.nodes = []; observers.push(this);} observe(n) {this.nodes.push(n);} unobserve() {} }
  class MutationObserver { constructor(fn) {this.fn = fn; this.targets = []; observers.push(this);} observe(n, options) {this.targets.push({node:n, options});} disconnect() {} }
  const window = {ResizeObserver, visualViewport:{height:800, offsetTop:0, addEventListener() {}}, __TAURI__:{core:{invoke:async () => ({platform})}}};
  const later = (fn, delay) => {const t = {fn, delay, cancelled:false}; timers.push(t); return t;};
  const flushFrames = () => {while (frames.length) frames.shift()();};
  const flushTimers = delay => {for (const t of timers.splice(0)) if (!t.cancelled && t.delay === delay) t.fn();};
  vm.runInNewContext(fs.readFileSync(path.join(dist, 'mobile-layout.js'), 'utf8'), {window, document:{documentElement:root, querySelector:s => nodes[s]}, ResizeObserver, MutationObserver, requestAnimationFrame:fn => frames.push(fn), setTimeout:later, clearTimeout:t => {if (t) t.cancelled = true;}, console});
  await new Promise(resolve => setImmediate(resolve));
  if (platform !== 'mobile') {assert.equal(observers.length, 0); assert.equal(stage.moved, undefined); return;}
  assert.equal(stage.moved, true);
  const resize = observers.find(o => o.nodes?.includes(history));
  assert.ok(resize);
  for (const n of [stage, bubble, status, toast]) assert.ok(resize.nodes.includes(n));
  const mutations = n => observers.filter(o => o.targets?.some(t => t.node === n && t.options.subtree && t.options.characterData && t.options.childList));
  assert.ok(mutations(history).length); assert.ok(mutations(bubble).length);
  history.clientHeight = 500; history.emit('scroll'); resize.fn(); flushFrames(); assert.equal(history.scrollTop, 1000, 'shrink does not erase sticky intent');
  history.scrollTop = 500; flushTimers(120); assert.equal(history.scrollTop, 1000, 'delayed pin retries');
  history.emit('touchstart'); history.scrollTop = 300; history.emit('scroll'); resize.fn(); flushFrames(); flushTimers(120); assert.equal(history.scrollTop, 300, 'user scroll up disables pin');
  history.emit('scroll'); mutations(bubble)[0].fn([]); flushFrames(); assert.equal(history.scrollTop, 300, 'non-user scroll does not change intent');
  window.__novaFollowOwnMessage(); flushFrames(); assert.equal(history.scrollTop, 1000, 'own message restores pin');
  history.scrollTop = 450; history.emit('scroll'); resize.fn(); flushFrames(); assert.equal(history.scrollTop, 1000, 'programmatic scroll cannot disable pin');
  history.emit('touchstart'); history.scrollTop = 480; history.emit('scroll'); history.scrollTop = 495; history.emit('scroll'); resize.fn(); flushFrames(); assert.equal(history.scrollTop, 1000, 'user return within 24px enables pin');
  const statusMutation = observers.find(o => o.targets?.some(t => t.node === status && t.options.attributes));
  status.dataset.state = 'error'; status.textContent = 'Error'; statusMutation.fn();
  status.emit('click'); assert.equal(status.textContent, '');
  status.textContent = 'Error'; statusMutation.fn(); flushTimers(5000); assert.equal(status.textContent, '');
}
(async () => {await run('mobile'); await run('desktop'); console.log('mobile resize, reply and status passed');})().catch(error => {console.error(error); process.exitCode = 1;});
