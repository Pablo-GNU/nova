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
// Current attachments belong inside the same scrolling content as the text.
assert.match(js, /renderMessage\(span, '', attachments\)/);
// A four-attachment balloon must fit above the composer and keep overflow in its content.
const fitSource = js.slice(js.indexOf('function fitCurrentBalloon('), js.indexOf('function draw('));
const fit = {getComputedStyle: () => ({lineHeight:'20',paddingTop:'0',paddingBottom:'0'})};
vm.runInNewContext(fitSource, fit);
const content = {style:{height:'200px'}, scrollHeight:200, clientHeight:200, scrollTop:0, querySelector:()=>null};
const balloon = {style:{}, querySelector:()=>content, getBoundingClientRect:()=>({height:228})};
fit.fitCurrentBalloon(balloon, 180);
assert.equal(content.style.height, '140px');
assert.equal(balloon.style.maxHeight, '180px');
assert(content.scrollHeight > parseFloat(content.style.height), 'four rows remain scrollable');
fit.fitCurrentBalloon(balloon, 60);
assert.equal(balloon.style.maxHeight, '60px', 'tiny budget fits above the composer');
assert.equal(content.style.height, '20px', 'content fits the reduced budget');
assert(content.scrollHeight > parseFloat(content.style.height), 'tiny balloon content remains scrollable');
const balloonTop = 8, composerTop = balloonTop + 60;
assert(balloonTop + parseFloat(balloon.style.maxHeight) <= composerTop, 'tiny balloon does not overlap composer');
const tinyContent = {style:{height:'200px'}, scrollHeight:200, clientHeight:200, scrollTop:0, querySelector:()=>null};
const tinyBalloon = {style:{}, querySelector:()=>tinyContent, getBoundingClientRect:()=>({height:228})};
fit.fitCurrentBalloon(tinyBalloon, 30);
assert.equal(tinyContent.style.height, '20px', 'text-only tiny budget retains one line');
assert.equal(tinyBalloon.style.maxHeight, '40px', 'text-only minimum budget is restored');
assert(tinyContent.scrollHeight > parseFloat(tinyContent.style.height), 'tiny text remains scrollable');
// Model six 44px rows plus five 4px gaps and 20px text in the actual fit function.
const list = {rows:6};
const combined = {style:{height:'auto'}, scrollHeight:309, scrollTop:0, querySelector:selector=>selector === '.message-attachments' ? list : null,
  get clientHeight() { return this.style.height === 'auto' ? this.scrollHeight : parseFloat(this.style.height); }};
const framed = {style:{}, querySelector:()=>combined, getBoundingClientRect:()=>({height:combined.clientHeight+28})};
fit.fitCurrentBalloon(framed, 180);
assert.equal(combined.querySelector('.message-attachments'), list);
assert.equal(framed.getBoundingClientRect().height, 180, 'frame encloses the visible content and padding');
assert(combined.scrollHeight > combined.clientHeight, 'text and all six rows share the scroll viewport');
assert(8 + framed.getBoundingClientRect().height <= 200 - 12, 'frame bottom respects composer gap');
combined.style.height = 'auto'; framed.style.maxHeight = 'none';
fit.fitCurrentBalloon(framed, 400);
assert.equal(framed.getBoundingClientRect().height, 337, 'fitting content grows without scrolling');
assert.equal(combined.clientHeight, combined.scrollHeight);
// Exercise the real draw loop's fitting and history guard with both balloon types.
const drawSource = js.slice(js.indexOf('function draw('), js.indexOf('function drawMobile('));
const loop = drawSource.slice(drawSource.indexOf('elements.forEach(el=>{'), drawSource.indexOf('let b=el.getBoundingClientRect()')) + '});';
const fitted = [], historyPath = {setAttribute(){}};
const currentBalloon = {dataset:{tail:'nova'}, closest:()=>null};
const historyBalloon = {dataset:{tail:'nova'}, closest:()=>({}), getBoundingClientRect:()=>({width:100,height:100}), querySelector:()=>historyPath};
vm.runInNewContext(loop, {elements:[historyBalloon,currentBalloon], nova:currentBalloon, frame:{querySelector:()=>({getBoundingClientRect:()=>({top:100})})}, originY:0, fitCurrentBalloon:el=>fitted.push(el), balloonPath:()=>''});
assert.deepEqual(fitted, [currentBalloon], 'history balloons are never fitted');
assert.match(css, /\.balloon \.message-file-icon\{[^}]*width:36px;height:36px/);
assert.match(css, /\.balloon \.message-file-details\{[^}]*white-space:nowrap/);
console.log('history geometry: 3 entry counts and compact balloon passed');
