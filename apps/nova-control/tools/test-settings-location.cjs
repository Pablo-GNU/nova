const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const html = fs.readFileSync(path.join(__dirname, '../dist/index.html'), 'utf8');
assert.match(html, /id="settings-location"[^>]*maxlength="100"[^>]*placeholder="Ciudad, país"/);
assert.match(html, /Ubicación por defecto/);
assert.match(html, /Nova la usa para el tiempo y otras consultas cuando no nombras un lugar\. Si está vacía, te preguntará\./);
console.log('location settings structure passed');
