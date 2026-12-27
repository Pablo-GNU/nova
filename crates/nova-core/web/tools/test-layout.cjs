const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const read = name => fs.readFileSync(path.join(__dirname, '..', name), 'utf8');
test('favicon uses an inline empty icon', () => {
  assert.match(read('index.html'), /<link rel="icon" href="data:,">/);
});
test('desktop scrolling and keyboard access stay in the content column', () => {
  const html = read('index.html');
  const css = read('app.css');
  assert.match(html, /id="page"[^>]*tabindex="0"/);
  assert.match(css, /@media\s*\(min-width:\s*701px\)/);
  assert.match(css, /height:100dvh/);
  assert.match(css, /overflow-y:auto/);
  assert.match(css, /scrollbar-color:/);
  assert.match(css, /h2\[tabindex="-1"\]:focus/);
});
test('mobile pages except home use a compact artwork strip in document flow', () => {
  const html = read('index.html');
  const css = read('app.css');
  const app = read('app.js');
  assert.match(app, /classList\.toggle\('compact-page', current !== 'inicio'\)/);
  assert.ok(html.indexOf('class="host"') < html.indexOf('class="speech"'));
  assert.ok(html.indexOf('class="speech"') < html.indexOf('id="page"'));
  assert.match(html, /class="host"[^]*class="pablo"[^]*class="gentle"/);
  assert.match(css, /\.scene\.compact-page\s*\{[^}]*display:\s*grid/);
  assert.match(css, /\.scene\.compact-page\s*\{[^}]*grid-template-columns:\s*96px/);
  assert.match(css, /\.compact-page \.host\s*\{[^}]*position:\s*relative/);
  assert.match(css, /\.compact-page \.host\s*\{[^}]*height:\s*96px/);
  assert.match(css, /\.compact-page \.speech\s*\{[^}]*position:\s*relative/);
  assert.match(css, /\.compact-page \.speech::before\s*\{[^}]*border-right/);
  assert.match(css, /\.scene\.compact-page \.scene-content\s*\{[^}]*margin:\s*0/);
  assert.match(css, /\.bottom-nav\s*\{[^}]*padding-bottom:\s*env\(safe-area-inset-bottom/);
  assert.match(css, /\.scene\s*\{[^}]*padding-bottom:\s*calc\(.*safe-area-inset-bottom/);
  assert.match(css, /\.provider-link\s*\{[^}]*margin:\s*12px 0 4px/);
});
test('mobile home retains its artwork spacing', () => {
  const css = read('app.css');
  assert.match(css,
    /\.scene-content,\s*\.brain-page \.scene-content\s*\{[^}]*margin-bottom:\s*420px/);
  assert.match(css,
    /\.speech,\s*\[data-theme=gentle\] \.speech\s*\{[^}]*bottom:\s*calc\(258px/);
});
test('device rows are compact, with pairing above the list', () => {
  const app = read('app.js');
  assert.ok(app.indexOf("deviceButton('Vincular un equipo'") <
    app.indexOf('for (const device of view.devices)'));
  assert.match(app, /device-row/);
  assert.match(app, /device-state/);
  assert.match(app, /Quién puede aprobar se cambia desde el servidor\./);
  assert.match(app, /deviceView === 'list' && previousDeviceView === undefined/);
  assert.match(app, /No es la misma[\s\S]{0,150}secondary/);
});
