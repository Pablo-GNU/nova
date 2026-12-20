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
  const events = {}, historyEvents = {}, observers = [], timers = [], classes = new Set();
  const root = {classList:{toggle(name, on) { on ? classes.add(name) : classes.delete(name); }}, style:{setProperty() {}}};
  const history = {scrollTop:400, scrollHeight:1000, clientHeight:600, addEventListener(name, fn) {historyEvents[name] = fn;}};
  const bubble = {};
  const statusEvents = {};
  const status = {textContent:'', dataset:{}, addEventListener(name, fn) {statusEvents[name] = fn;}};
  let currentBubble = null;
  const stage = {querySelector() {return currentBubble;}, appendChild(node) {assert.equal(node, status); this.moved = true;}};
  const nodes = {'.history-scroll':history, '.nova-line':bubble, '.stage':stage, '#voice-status':status};
  class ResizeObserver { constructor(fn) {this.fn = fn; this.nodes = []; observers.push(this);} observe(node) {this.nodes.push(node);} }
  class MutationObserver { constructor(fn) {this.fn = fn; observers.push(this);} observe(node) {this.target = node;} }
  const window = {ResizeObserver, visualViewport:{height:800, offsetTop:0, addEventListener() {}}, __TAURI__:{core:{invoke:async () => ({platform})}}};
  vm.runInNewContext(fs.readFileSync(path.join(dist, 'mobile-layout.js'), 'utf8'), {window, document:{documentElement:root, querySelector:s => nodes[s]}, ResizeObserver, MutationObserver, setTimeout:fn => {timers.push(fn); return timers.length;}, clearTimeout() {}, console});
  await new Promise(resolve => setImmediate(resolve));
  if (platform !== 'mobile') {assert.equal(observers.length, 0); assert.equal(stage.moved, undefined); return;}
  assert.equal(stage.moved, true);
  const resize = observers.find(o => o.nodes?.includes(history));
  assert.ok(resize);
  assert.ok(resize.nodes.includes(stage), 'status container is observed');
  assert.ok(resize.nodes.includes(status), 'voice status is observed');
  currentBubble = bubble; observers.find(o => o.target === stage).fn();
  assert.ok(resize.nodes.includes(bubble));
  history.clientHeight = 500; resize.fn(); assert.equal(history.scrollTop, 1000);
  history.scrollTop = 470; historyEvents.scroll(); history.clientHeight = 450; resize.fn(); assert.equal(history.scrollTop, 470);
  history.scrollTop = 530; historyEvents.scroll(); history.clientHeight = 400; resize.fn(); assert.equal(history.scrollTop, 1000);
  history.scrollTop = 600; historyEvents.scroll(); resize.fn(); assert.equal(history.scrollTop, 1000);
  history.scrollTop = 300; historyEvents.scroll(); resize.fn(); assert.equal(history.scrollTop, 300);
  const mutation = observers.find(o => o.target === status);
  status.dataset.state = 'error'; status.textContent = 'Error'; mutation.fn(); assert.equal(timers.length, 1);
  statusEvents.click(); assert.equal(status.textContent, '');
  status.textContent = 'Error'; mutation.fn(); timers.at(-1)(); assert.equal(status.textContent, '');
}
(async () => {await run('mobile'); await run('desktop'); console.log('mobile resize, reply and status passed');})().catch(error => {console.error(error); process.exitCode = 1;});
