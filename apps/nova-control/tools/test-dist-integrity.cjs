const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const dist = path.join(__dirname, '../dist');
assert.ok(fs.readFileSync(path.join(dist, 'index.html'), 'utf8').trimEnd().endsWith('</main></body></html>'));
function check(dir) {
  for (const entry of fs.readdirSync(dir, {withFileTypes: true})) {
    const file = path.join(dir, entry.name);
    if (entry.isDirectory()) check(file);
    else if (entry.isFile()) {
      const contents = fs.readFileSync(file);
      assert.equal(contents.includes(Buffer.from('more lines in file')), false, file);
      assert.equal(contents.includes(Buffer.from('Use offset=')), false, file);
    }
  }
}
check(dist);
console.log('dist integrity passed');
