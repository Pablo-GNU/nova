const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const dir = __dirname;
const css = fs.readFileSync(path.join(dir, '../dist/app.css'), 'utf8');
const html = fs.readFileSync(path.join(dir, 'mobile-preview.html'), 'utf8');
const preview = fs.readFileSync(path.join(dir, 'mobile-preview-run.js'), 'utf8');
function rule(selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = css.match(new RegExp(escaped + '\\{([^}]*)\\}'));
  assert.ok(match, `missing ${selector}`);
  return match[1];
}
for (const selector of ['.platform-mobile .stage', '.platform-mobile .frame .stage .art', '.platform-mobile .frame .stage .nova-line']) {
  const body = rule(selector);
  assert.match(body, /position:relative/);
  assert.doesNotMatch(body, /margin-top\s*:\s*-/);
}
const history = rule('.platform-mobile .history-scroll');
assert.match(history, /padding:8px 12px/);
assert.match(html, /href="\.\.\/dist\/"/);
assert.match(html, /src="comic\.js"/);
assert.match(html, /src="mobile-layout\.js"/);
assert.match(preview, /cuentame algo mas/);
assert.match(preview, /data-preview/);
console.log('mobile preview structural checks passed');
