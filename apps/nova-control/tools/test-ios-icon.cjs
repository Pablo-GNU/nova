const assert = require('node:assert/strict');
const fs = require('node:fs');
const zlib = require('node:zlib');
const path = require('node:path');
const root = path.resolve(__dirname, '../../..');
const css = fs.readFileSync(path.join(root, 'apps/nova-control/dist/app.css'), 'utf8');
assert.match(css, /--panel:#26183d;.*?--dot:#583b77/);
const png = fs.readFileSync(path.join(root, 'apps/nova-control/src-tauri/icons/ios-source.png'));
assert.equal(png.readUInt32BE(16), 1024);
assert.equal(png.readUInt32BE(20), 1024);
assert.equal(png[25], 6);
let offset = 8, chunks = [];
while (offset < png.length) {
  const n = png.readUInt32BE(offset), type = png.toString('ascii', offset + 4, offset + 8);
  if (type === 'IDAT') chunks.push(png.subarray(offset + 8, offset + 8 + n));
  offset += n + 12;
}
const pixels = zlib.inflateSync(Buffer.concat(chunks));
const pixel = (x, y) => [...pixels.subarray(y * 4097 + 1 + x * 4, y * 4097 + 5 + x * 4)];
assert.deepEqual(pixel(0, 0), [0x26, 0x18, 0x3d, 255]);
assert.deepEqual(pixel(6, 6), [0x58, 0x3b, 0x77, 255]);
assert.deepEqual(pixel(18, 6), pixel(6, 6));
for (let y = 0; y < 1024; y++) for (let x = 0; x < 1024; x++) assert.equal(pixel(x, y)[3], 255);
const ci = fs.readFileSync(path.join(root, 'codemagic.yaml'), 'utf8');
assert.match(ci, /npm run tauri -- ios init --ci[\s\S]*npm run tauri -- icon src-tauri\/icons\/ios-source\.png/);
assert.match(ci, /gen\/apple\/Assets\.xcassets\/AppIcon\.appiconset\/AppIcon-512@2x\.png/);
console.log('iOS icon background, opacity and CI wiring passed');
