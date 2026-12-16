const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const sandbox = {window: {}};
vm.runInNewContext(fs.readFileSync('apps/nova-control/dist/comic.js', 'utf8'), sandbox);
const {slotFor, balloonRect} = sandbox.window.Comic;
assert.equal(typeof slotFor, 'function');
assert.equal(typeof balloonRect, 'function');
for (const [width, height] of [[900, 500], [480, 500], [320, 350], [1200, 700]]) {
  const pablo = {width, height, avatar:'linux-1', balloonHeight:180};
  const gentle = {...pablo, avatar:'gentleman'};
  const ps = slotFor(pablo), gs = slotFor(gentle);
  assert.deepEqual(ps, gs, 'slot must not depend on avatar');
  assert.deepEqual(balloonRect(ps, pablo), balloonRect(gs, gentle), 'balloon must not depend on avatar');
  assert(ps.width > 0 && ps.height > 0);
  const rect = balloonRect(ps, pablo);
  assert(rect.width > 0 && rect.x >= 0 && rect.x + rect.width <= width);
  if (rect.mode === 'side') assert(rect.x >= ps.x + ps.width * .9 + 8, 'balloon clears both faces');
  else assert(rect.y + rect.height <= ps.y + 1 || rect.y === 8, 'narrow placement is above the slot when space permits');
}
const wideSlot = slotFor({width:900,height:500});
const wideBalloon = balloonRect(wideSlot, {width:900,height:500,balloonHeight:180});
assert.equal(wideSlot.width, 320);
assert.equal(wideBalloon.mode, 'side');
assert(wideBalloon.x >= 340 && wideBalloon.x <= 360);
assert(wideBalloon.width > 500);
console.log('avatar geometry: 4 frame sizes passed');
