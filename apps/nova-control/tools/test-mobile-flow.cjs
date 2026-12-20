const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const css = fs.readFileSync(path.join(__dirname, '../dist/app.css'), 'utf8');
function rule(selector) {
  const match = css.match(new RegExp(selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + '\\{([^}]*)\\}'));
  assert.ok(match, `missing ${selector}`);
  return match[1];
}
assert.match(rule('.platform-mobile .frame'), /display:flex;flex-direction:column/);
const history = rule('.platform-mobile .history-scroll');
assert.match(history, /flex:1 1 0%/);
assert.match(history, /min-height:0/);
assert.match(history, /overflow-y:auto/);
assert.match(history, /position:relative/);
const stage = rule('.platform-mobile .stage');
assert.match(stage, /position:relative/);
assert.doesNotMatch(stage, /position:(absolute|fixed)/);
assert.match(stage, /overflow:hidden/);
console.log('mobile flow structure passed');
