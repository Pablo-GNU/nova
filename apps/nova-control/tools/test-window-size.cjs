const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const root = path.join(__dirname, '../src-tauri');
const read = name => JSON.parse(fs.readFileSync(path.join(root, name), 'utf8'));
const base = read('tauri.conf.json').app.windows.find(window => window.label === 'main');
const desktop = read('tauri.windows.conf.json').app.windows;
const main = desktop.find(window => window.label === 'main');
assert.equal(main.minWidth, 900); assert.equal(main.minHeight, 1000);
assert(main.width >= main.minWidth); assert(main.height >= main.minHeight);
assert.equal(base.minWidth, undefined); assert.equal(base.minHeight, undefined);
assert.deepEqual(desktop.find(window => window.label === 'avatar'), read('tauri.linux.conf.json').app.windows.find(window => window.label === 'avatar'));
const html = fs.readFileSync(path.join(__dirname, '../dist/index.html'), 'utf8');
for (const [id,label] of [['files-open','Archivos'],['chat-attach','Adjuntar']]) {
  const button = html.match(new RegExp(`<button\\b[^>]*id="${id}"[^>]*>[\\s\\S]*?</button>`))?.[0];
  assert(button, id); assert(!/[📁📎]/u.test(button)); assert.match(button, /<svg\b[^>]*aria-hidden="true"/); assert(button.includes(label));
}
console.log('desktop minimum size and button icons passed');
