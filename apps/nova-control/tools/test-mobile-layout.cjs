const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const dist = path.join(__dirname, '../dist');
const html = fs.readFileSync(path.join(dist, 'index.html'), 'utf8');
const css = fs.readFileSync(path.join(dist, 'app.css'), 'utf8');
assert.match(html, /<script src="mobile-layout\.js" defer><\/script>/);
assert.match(html, /class="settings-overlay mobile-sheet"/);
assert.match(html, /class="attention-overlay mobile-sheet"/);
assert.match(html, /class="conversation-overlay mobile-slide-over"/);
assert.match(css, /\.platform-mobile[^\n]*\.mobile-sheet/);
assert.match(css, /\.platform-mobile[^\n]*\.mobile-slide-over/);
assert.match(css, /\.platform-mobile[^\n]*min-height:\s*44px/);
assert.match(css, /var\(--mobile-viewport-height/);
assert.match(css, /\.comic-panel\{[^}]*width:min\(480px,100%\)/);
assert.match(css, /#settings-dialog>\.settings-panel\{[^}]*width:min\(1120px,100%\)[^}]*height:min\(760px,100%\)/);
assert.match(css, /\.settings-layout\{[^}]*grid-template-columns:190px minmax\(0,1fr\)/);
assert.match(css, /\.settings-content\{[^}]*overflow-y:auto;overflow-x:hidden/);
assert.match(css, /@media\(max-width:759px\)/);
assert.match(css, /\.platform-mobile #settings-dialog>\.settings-panel\{[^}]*env\(safe-area-inset-top\)/);
const remoteCss = fs.readFileSync(path.join(dist, 'desktop-control.css'), 'utf8');
assert.match(remoteCss, /\.desktop-stop\s*\{[^}]*flex\s*:\s*none[^}]*white-space\s*:\s*nowrap/);
assert.match(remoteCss, /\.desktop-banner\s*\{[^}]*max-height\s*:\s*35/);
const bannerZ = Number(remoteCss.match(/\.desktop-banner\s*\{[^}]*z-index\s*:\s*(\d+)/)[1]);
for (const [file, selector] of [['app.css', 'conversation-overlay'],
  ['app.css', 'settings-overlay'], ['attention.css', 'attention-overlay'],
  ['desktop-control.css', 'desktop-dialog']]) {
  const source = fs.readFileSync(path.join(dist, file), 'utf8');
  const match = source.match(new RegExp(`\\.${selector}\\s*\\{[^}]*z-index\\s*:\\s*(\\d+)`));
  assert.ok(match && Number(match[1]) > bannerZ, selector);
}
assert.match(fs.readFileSync(path.join(dist, 'desktop-control.js'), 'utf8'), /ResizeObserver/);
async function run(platform) {
  const classes = new Set(), styles = {}, handlers = {}, calls = [];
  const root = {classList:{toggle(name, on) { on ? classes.add(name) : classes.delete(name); }}, style:{setProperty(name, value) { styles[name] = value; }}};
  const visualViewport = {height:844, offsetTop:0, addEventListener(name, fn) { handlers[name] = fn; }};
  const window = {visualViewport, __TAURI__:{core:{invoke: async name => {calls.push(name); return {platform};}}}};
  vm.runInNewContext(fs.readFileSync(path.join(dist, 'mobile-layout.js'), 'utf8'), {window, document:{documentElement:root, querySelector() { return null; }}, console});
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(calls, ['settings_get']);
  assert.equal(classes.has('platform-mobile'), platform === 'mobile');
  if (platform === 'mobile') {
    assert.equal(styles['--mobile-viewport-height'], '844px');
    visualViewport.height = 500; visualViewport.offsetTop = 20; handlers.resize();
    assert.equal(styles['--mobile-viewport-height'], '500px');
    assert.equal(styles['--mobile-viewport-top'], '20px');
    visualViewport.offsetTop = 7; handlers.scroll();
    assert.equal(styles['--mobile-viewport-top'], '7px');
  } else assert.deepEqual(Object.keys(styles), []);
}
(async () => { await run('mobile'); await run('desktop'); console.log('mobile layout, platform and visual viewport passed'); })().catch(error => { console.error(error); process.exitCode = 1; });
