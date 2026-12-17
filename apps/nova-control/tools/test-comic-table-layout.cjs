const assert = require('node:assert/strict');
const fs = require('node:fs');
const css = fs.readFileSync(require('node:path').join(__dirname, '../dist/app.css'), 'utf8');
assert.match(css, /--table-balloon-max-width\s*:\s*100%/);
assert.match(css, /\.history-item:has\(table\)\s*\{[^}]*width\s*:\s*max-content[^}]*max-width\s*:\s*var\(--table-balloon-max-width\)/);
assert.match(css, /\.nova-line>span[^{}]*\{[^}]*overflow-x\s*:\s*hidden/);
assert.match(css, /\.balloon table\s*\{[^}]*max-width\s*:\s*100%[^}]*table-layout\s*:\s*auto/);
assert.match(css, /\.balloon th,\s*\.balloon td\s*\{[^}]*padding\s*:\s*3px 6px[^}]*overflow-wrap\s*:\s*break-word[^}]*word-break\s*:\s*normal/);
console.log('comic table layout rules passed');
