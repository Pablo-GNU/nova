const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const dist = path.join(__dirname, '../dist');
const window = {};
vm.runInNewContext(fs.readFileSync(path.join(dist, 'comic.js'), 'utf8'), {window});
const place = window.Comic.thoughtRect;
assert.equal(typeof place, 'function');
const overlaps = (a, b) => a.left < b.right && a.right > b.left &&
  a.top < b.bottom && a.bottom > b.top;
for (const width of [320, 390, 760, 895]) {
  for (const height of [120, 300, 420]) {
    const area = {left:0, top:0, right:width, bottom:height};
    const obstacles = [{left:width * .5, top:height * .5, right:width, bottom:height},
      {left:0, top:height - 24, right:120, bottom:height}];
    const result = place(area, obstacles, {left:20, top:height / 2, right:220, bottom:height});
    assert.ok(result.left >= 0 && result.top >= 0 && result.right <= width &&
      result.bottom <= height);
    assert.ok(obstacles.every(item => !overlaps(result, item)));
    assert.ok(result.right > result.left);
  }
}
// Rectangles measured in the desktop thinking preview; narrow art is fitted to the stage.
const measured = [
  {area:{left:9, top:196.2, right:311, bottom:471},
    art:{left:-5.2, top:262.1, right:174.3, bottom:441.6},
    obstacles:[{left:279.1, top:308.5, right:300, bottom:459},
      {left:233.5, top:283.5, right:288, bottom:301.5},
      {left:18, top:438, right:98.6, bottom:459}]},
  {area:{left:9, top:421, right:381, bottom:835},
    art:{left:-9.2, top:565.8, right:233.7, bottom:808.7},
    obstacles:[{left:294, top:672.5, right:370, bottom:823},
      {left:303.5, top:647.5, right:358, bottom:665.5},
      {left:18, top:802, right:98.6, bottom:823}]},
  {area:{left:9, top:244.2, right:751, bottom:591},
    art:{left:9.8, top:216.1, right:366.4, bottom:572.8},
    obstacles:[{left:399.9, top:438.5, right:729, bottom:570},
      {left:662.5, top:413.5, right:717, bottom:431.5},
      {left:46, top:558, right:126.6, bottom:579}]},
  {area:{left:9, top:599, right:886, bottom:1013},
    art:{left:9.8, top:637.9, right:366.4, bottom:994.6},
    obstacles:[{left:475.5, top:860.5, right:864, bottom:992},
      {left:797.5, top:835.5, right:852, bottom:853.5},
      {left:46, top:980, right:126.6, bottom:1001}]},
];
for (const {area, obstacles, art} of measured) {
  const result = place(area, obstacles, art);
  assert.ok(!overlaps(result, art), 'cloud must avoid the measured avatar');
  assert.ok(result.right - result.left >= 80);
  const gapX = Math.max(0, art.left - result.right, result.left - art.right);
  const gapY = Math.max(0, art.top - result.bottom, result.top - art.bottom);
  assert.ok(Math.hypot(gapX, gapY) <= 40, 'cloud is close to the head');
  assert.ok(result.bottom <= art.top || result.left >= art.right,
    'cloud is above or to the right of the head');
  assert.ok(obstacles.every(item => !overlaps(result, item)));
}
const tinyArea = {left:0, top:0, right:100, bottom:100};
const tinyArt = {left:0, top:0, right:90, bottom:100};
const fallback = place(tinyArea, [], tinyArt);
assert.ok(overlaps(fallback, tinyArt), 'fallback may overlap art if no 80px cloud fits');
assert.equal(fallback.right - fallback.left, 100);
const blocked = {left:0, top:0, right:20, bottom:100};
const safeFallback = place(tinyArea, [blocked], tinyArt);
assert.ok(overlaps(safeFallback, tinyArt));
assert.ok(!overlaps(safeFallback, blocked), 'fallback still avoids other obstacles');
const aboveArt = {left:0, top:120, right:160, bottom:280};
const above = place({left:0, top:0, right:320, bottom:300}, [], aboveArt);
assert.ok(above.bottom <= aboveArt.top, 'prefer a good-sized cloud above the art');
const html = fs.readFileSync(path.join(dist, 'index.html'), 'utf8');
const cloud = html.match(/<svg class="thought"[\s\S]*?<\/svg>/)[0];
const circles = [...cloud.matchAll(/<circle cx="(\d+)" cy="(\d+)"/g)]
  .map(match => ({x:Number(match[1]), y:Number(match[2])}));
assert.equal(circles.length, 3);
for (let i = 1; i < circles.length; i++) {
  assert.ok(circles[i].x < circles[i - 1].x && circles[i].y > circles[i - 1].y,
    'trail leads down-left');
}
const css = fs.readFileSync(path.join(dist, 'app.css'), 'utf8');
assert.match(css, /\.conversation-actions button:disabled\s*\{[^}]*opacity:\s*1/);
console.log('thought placement and opaque disabled toolbar passed');
