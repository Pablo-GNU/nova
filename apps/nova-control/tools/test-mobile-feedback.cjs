const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const css = fs.readFileSync(path.join(__dirname, '../dist/app.css'), 'utf8');
const js = fs.readFileSync(path.join(__dirname, '../dist/comic.js'), 'utf8');
const html = fs.readFileSync(path.join(__dirname, '../dist/index.html'), 'utf8');
function rule(selector) {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = css.match(new RegExp(escaped + '\\{([^}]*)\\}'));
  assert.ok(match, `missing ${selector}`);
  return match[1];
}
assert.match(html, /class="mobile-header"[\s\S]*class="conversation-actions"[\s\S]*class="toggle"[\s\S]*<\/header>[\s\S]*class="history-scroll"/);
assert.match(rule('.platform-mobile .mobile-header'), /display:flex/);
assert.match(rule('.platform-mobile .conversation-actions'), /position:static/);
assert.match(rule('.platform-mobile .toggle'), /position:static/);
assert.match(rule('.platform-mobile .history-scroll'), /flex:1 1 0%/);
assert.match(rule('.platform-mobile .stage'), /display:grid/);
assert.match(rule('.platform-mobile .frame .stage .art'), /width:80px.*height:80px/);
assert.match(rule('.platform-mobile .frame .stage .nova-line'), /max-height:calc\(var\(--mobile-viewport-height/);
assert.match(rule('.platform-mobile .nova-line>span'), /overflow-y:auto/);
assert.match(rule('.platform-mobile .nova-line table'), /width:max-content/);
assert.match(js, /if \(document\.documentElement\?\.classList\.contains\('platform-mobile'\)\) \{\s*drawMobile\(frame\);\s*\} else \{\s*draw\(frame\);/);
assert.match(js, /function drawMobile\(frame\)/);
assert.match(css, /\.stage\{flex:0 0 min\(420px, 60%\)\}/);
assert.match(js, /function draw\(frame\)\{const layoutStage=/);
console.log('mobile feedback layout structure passed');
