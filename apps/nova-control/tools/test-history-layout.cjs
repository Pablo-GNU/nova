const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const css = fs.readFileSync(require('node:path').join(__dirname,'../dist/app.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
const js = fs.readFileSync(require('node:path').join(__dirname,'../dist/comic.js'), 'utf8');
const rules = [...css.matchAll(/([^{}]+)\{([^{}]*)\}/g)];
function declarations(selector) {
  return Object.fromEntries(rules.filter(([, s]) => s.trim() === selector)
    .flatMap(([, , body]) => body.split(';').filter(Boolean).map(d => d.split(/:(.*)/s).slice(0, 2).map(x => x.trim()))));
}
const historyStyle = declarations('.history-scroll');
const stageStyle = declarations('.stage');
const firstStyle = declarations('.history-scroll .history-item:first-child');
assert.equal(historyStyle.flex, '1 1 0%');
assert.equal(stageStyle.flex, '0 0 min(420px, 60%)');
assert.equal(firstStyle['margin-top'], 'auto');
assert.equal(historyStyle['overflow-y'], 'auto');
assert.match(historyStyle['mask-image'], /transparent 0.*#000 32px/);
assert.doesNotMatch(historyStyle['mask-image'], /transparent 100%/);
assert.doesNotMatch(js, /history\.style\.flexBasis\s*=/);
const padding = historyStyle.padding.split(/\s+/).map(parseFloat);
const bottomPadding = padding[2];
const gap = parseFloat(historyStyle.gap);
// Use stubbed 60px item heights and the actual CSS dimensions. Execute the real
// addHistory function with a DOM stub; emulate flex auto margins and scroll bounds.
for (const count of [1, 3, 20]) {
  const viewport = 500, height = 60;
  const history = {items: [], clientHeight: viewport, _scrollTop: 0,
    get scrollHeight() { return Math.max(viewport, padding[0] + this.items.length * height + Math.max(0, this.items.length - 1) * gap + bottomPadding); },
    get scrollTop() { return this._scrollTop; },
    set scrollTop(value) { this._scrollTop = Math.max(0, Math.min(value, this.scrollHeight - viewport)); },
    append(item) { this.items.push(item); }};
  const element = () => ({dataset:{}, setAttribute(){}, append(){}});
  const source = js.slice(js.indexOf('function addHistory('), js.indexOf('function setCurrent('));
  const sandbox = {history, frame:{}, document:{createElement:element, createElementNS:element}, requireFrame(){}, relayout(){}, resizeHistory(){}, renderMarkdown:s=>s};
  vm.runInNewContext(source, sandbox);
  for (let i = 0; i < count; i++) sandbox.addHistory({who:'nova', text:`entry ${i}`});
  const content = count * height + (count - 1) * gap;
  const firstTop = Math.max(padding[0], viewport - bottomPadding - content);
  const newestBottom = firstTop + content - history.scrollTop;
  assert(viewport - newestBottom >= 0 && viewport - newestBottom <= 12, `${count}: gap ${viewport - newestBottom}px`);
  if (count === 20) {
    assert(history.scrollHeight > viewport, 'history must overflow');
    assert.equal(history.scrollTop, history.scrollHeight - viewport, 'new entries scroll to bottom');
  }
}
console.log('history geometry: 3 entry counts passed');
