const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const window = {};
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/comic.js'), 'utf8'), {window});
const {shouldFollow} = window.Comic;
assert.equal(typeof shouldFollow, 'function');
assert.equal(shouldFollow(0, 100, 50, false), true);
assert.equal(shouldFollow(30, 100, 50, true), false);
assert.equal(shouldFollow(46, 100, 50, true), true);
assert.equal(shouldFollow(45, 100, 50, true), false);
assert.equal(shouldFollow(0, 40, 50, true), true);
const css = fs.readFileSync(require('node:path').join(__dirname,'../dist/app.css'), 'utf8');
assert.match(css, /--balloon-text-size\s*:\s*\d+px/);
const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)];
for (const selector of ['.history-item span', '.user-line>span', '.nova-line>span', '.composer .input']) {
  assert(rules.some(([, selectors, declarations]) => selectors.split(',').some(s => s.trim() === selector) && /font-size\s*:\s*var\(--balloon-text-size\)/.test(declarations)), `missing shared font size for ${selector}`);
}
// Exercise the public layout API with a zero-size frame (geometry is not needed here).
function element() {
  return {handlers: {}, classList: {toggle() {}, add() {}, remove() {}},
    addEventListener(name, fn) { this.handlers[name] = fn; },
    fire(name) { this.handlers[name]({currentTarget: this}); }};
}
const span = Object.assign(element(), {scrollTop: 0, scrollHeight: 100, clientHeight: 20, textContent: ''});
const input = Object.assign(element(), {scrollTop: 0, scrollHeight: 100, value: 'typing', selectionStart: 6, selectionEnd: 6});
const current = Object.assign(element(), {isConnected: true, remove() { this.isConnected = false; }, querySelector(selector) { return selector === ':scope > span' ? span : null; }});
const stage = {append() { current.isConnected = true; }};
const history = element();
const frame = {querySelector(selector) { return ({'.history-scroll': history, '.stage': stage, '.nova-line': current, '.art': {}, '.composer .input': input, '.gentle-tail': null})[selector]; }, getBoundingClientRect() { return {width: 0, height: 0}; }};
const sandbox = {window: {}, ResizeObserver: class {observe() {} disconnect() {}}, document: {}};
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/comic.js'), 'utf8'), sandbox);
const comic = sandbox.window.Comic;
comic.init(frame);
comic.setCurrent({text: 'first', streaming: true});
assert.equal(span.scrollTop, 100, 'stream follows first update');
span.scrollTop = 30; span.fire('scroll'); span.scrollHeight = 120;
comic.setCurrent({text: 'first second', streaming: true});
assert.equal(span.scrollTop, 30, 'manual upward scroll is preserved');
span.scrollTop = 97; span.fire('scroll'); span.scrollHeight = 150;
comic.setCurrent({text: 'first second third', streaming: true});
assert.equal(span.scrollTop, 150, 'returning within four pixels resumes following');
span.scrollTop = 20; span.fire('scroll');
comic.clearCurrent();
span.scrollHeight = 200;
comic.setCurrent({text: 'new message', streaming: true});
assert.equal(span.scrollTop, 200, 'new message resumes following');
input.fire('input');
assert.equal(input.scrollTop, 100, 'typing at end follows the input');
// The real adapter relayouts again after each delta; measuring with height:auto
// temporarily removes overflow and browsers clamp the visible span's scrollTop.
const source = fs.readFileSync(require('node:path').join(__dirname,'../dist/comic.js'), 'utf8');
const app = fs.readFileSync(require('node:path').join(__dirname,'../dist/app.js'), 'utf8');
const html = fs.readFileSync(require('node:path').join(__dirname,'../dist/index.html'), 'utf8');
assert.match(html, /<div class="balloon nova-line"[\s\S]*?<span tabindex="0"/);
assert.match(css, /\.nova-line>span\{[^}]*overflow-y:auto/);
assert.match(app, /Comic\.setCurrent\(\{text: turn\.assistant, streaming: true,[^\n]+\);\s*Comic\.setState\('speaking'\)/);
let top = 80, height = '20px';
const measuredSpan = {scrollHeight: 100, querySelector: () => null, get scrollTop() { return top; },
  set scrollTop(value) { top = Math.max(0, Math.min(value, height === 'auto' ? 0 : 80)); },
  style: {get height() { return height; }, set height(value) { height = value; if (value === 'auto') top = 0; }}};
const measuredBalloon = {querySelector: () => measuredSpan};
const measuredFrame = {classList: {contains: () => false, remove() {}, add() {}},
  querySelector(selector) { return ({'.history-scroll': {}, '.nova-line': measuredBalloon, '.composer .input': null, '.thought': null})[selector]; }};
const layoutSource = source.slice(source.indexOf('function wholeLines('), source.indexOf('function historyPriority(')) + '\n' +
  source.slice(source.indexOf('function prepareLines('), source.indexOf('function draw(')) + '\n' +
  source.slice(source.indexOf('function setState('), source.indexOf('function setTheme('));
const layout = {frame: measuredFrame, requireFrame() {}, getComputedStyle: () => ({lineHeight: '20', paddingTop: '0', paddingBottom: '0'}),
  relayout() { layout.prepareLines(measuredFrame); }};
vm.runInNewContext(layoutSource, layout);
const svgThought = {attributes:new Set(['hidden']), removeAttribute(name) { this.attributes.delete(name); }, setAttribute(name) { this.attributes.add(name); }};
const originalQuery = measuredFrame.querySelector;
measuredFrame.querySelector = selector => selector === '.thought' ? svgThought : originalQuery(selector);
layout.setState('thinking');
assert(!svgThought.attributes.has('hidden'), 'thinking removes the SVG hidden attribute');
layout.setState('speaking');
assert(svgThought.attributes.has('hidden'), 'speaking hides the SVG thought');
assert.equal(measuredSpan.scrollTop, 80, 'post-delta state relayout preserves the visible balloon scroll');
measuredSpan.scrollTop = 30;
layout.setState('speaking');
assert.equal(measuredSpan.scrollTop, 30, 'state relayout preserves a manual reading position');
// History follows a newly appended user message after layout, on both platforms.
for (const platform of ['mobile', 'desktop']) {
  const queue = [], history = {scrollTop: 0, scrollHeight: 100, append() {}};
  const node = () => ({dataset: {}, setAttribute() {}, append() {}});
  const context = {history, document: {createElement: node, createElementNS: node},
    requireFrame() {}, relayout() {}, resizeHistory() {}, frame: {}, renderMarkdown: x => x,
    requestAnimationFrame: fn => queue.push(fn)};
  vm.runInNewContext(source.slice(source.indexOf('function addHistory('), source.indexOf('function setCurrent(')), context);
  context.addHistory({who: 'user', text: 'older'});
  assert.equal(queue.length, 0, 're-rendering old messages does not schedule a jump');
  context.addHistory({who: 'user', text: platform, followAfterLayout: true});
  history.scrollHeight = 250;
  assert.equal(queue.length, 1, `${platform}: schedule after layout`);
  queue.shift()();
  assert.equal(history.scrollTop, 250, `${platform}: follow new user message`);
}
console.log('comic scroll, balloon font and public API: passed');
