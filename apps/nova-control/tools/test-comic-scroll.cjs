const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const window = {};
vm.runInNewContext(fs.readFileSync('apps/nova-control/dist/comic.js', 'utf8'), {window});
const {shouldFollow} = window.Comic;
assert.equal(typeof shouldFollow, 'function');
assert.equal(shouldFollow(0, 100, 50, false), true);
assert.equal(shouldFollow(30, 100, 50, true), false);
assert.equal(shouldFollow(46, 100, 50, true), true);
assert.equal(shouldFollow(45, 100, 50, true), false);
assert.equal(shouldFollow(0, 40, 50, true), true);
const css = fs.readFileSync('apps/nova-control/dist/app.css', 'utf8');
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
vm.runInNewContext(fs.readFileSync('apps/nova-control/dist/comic.js', 'utf8'), sandbox);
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
console.log('comic scroll, balloon font and public API: 3 passed');
