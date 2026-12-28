const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const root = path.join(__dirname, '../src-tauri');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');
const base = JSON.parse(read('tauri.conf.json'));
assert.deepEqual(base.app.windows.map(window => window.label), ['main']);
for (const platform of ['windows', 'linux', 'macos']) {
  const config = JSON.parse(read(`tauri.${platform}.conf.json`));
  assert.deepEqual(config.app.windows.map(window => window.label), ['main', 'avatar']);
  const expected = platform === 'windows' ? {...base.app.windows[0],height:1000,minWidth:900,minHeight:1000} : base.app.windows[0];
  assert.deepEqual(config.app.windows[0], expected, `${platform} main window must match its platform config`);
}
const html = fs.readFileSync(path.join(__dirname, '../dist/index.html'), 'utf8');
assert.match(html, /name="viewport"[^>]*viewport-fit=cover/);
const css = fs.readFileSync(path.join(__dirname, '../dist/app.css'), 'utf8');
assert.match(css, /env\(safe-area-inset-bottom\)/);
assert.match(css, /env\(safe-area-inset-top\)/);
const avatar = JSON.parse(read('capabilities/avatar.json'));
assert.deepEqual(avatar.platforms, ['windows', 'linux', 'macOS']);
console.log('mobile configuration and desktop window separation passed');
