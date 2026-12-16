import { readFileSync, writeFileSync, mkdirSync, copyFileSync } from 'node:fs';
import { inflateSync, deflateSync } from 'node:zlib';

// Paths are relative to the repository root.
const assets = 'design/nova-control-avatar/assets/';
const icons = 'apps/nova-control/src-tauri/icons/';
const distAssets = 'apps/nova-control/dist/assets/';
const signature = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);

function crc(buffer) {
  let c = 0xffffffff;
  for (const byte of buffer) {
    c ^= byte;
    for (let i = 0; i < 8; i++) c = (c >>> 1) ^ ((c & 1) ? 0xedb88320 : 0);
  }
  return (c ^ 0xffffffff) >>> 0;
}
function chunk(type, data) {
  const name = Buffer.from(type), result = Buffer.alloc(data.length + 12);
  result.writeUInt32BE(data.length); name.copy(result, 4); data.copy(result, 8);
  result.writeUInt32BE(crc(Buffer.concat([name, data])), data.length + 8);
  return result;
}
// Adapted from the original avatar-cut utility: 8-bit, non-interlaced RGBA PNG.
function decode(file) {
  const bytes = readFileSync(file);
  if (!bytes.subarray(0, 8).equals(signature)) throw Error('Not a PNG');
  let offset = 8, width, height; const parts = [];
  while (offset < bytes.length) {
    const length = bytes.readUInt32BE(offset), type = bytes.toString('ascii', offset + 4, offset + 8);
    const data = bytes.subarray(offset + 8, offset + 8 + length);
    if (type === 'IHDR') {
      width = data.readUInt32BE(); height = data.readUInt32BE(4);
      if (data[8] !== 8 || data[9] !== 6 || data[10] !== 0 || data[11] !== 0 || data[12] !== 0) throw Error('Unsupported PNG format');
    }
    if (type === 'IDAT') parts.push(data);
    offset += length + 12;
    if (type === 'IEND') break;
  }
  const raw = inflateSync(Buffer.concat(parts)), stride = width * 4, pixels = Buffer.alloc(stride * height);
  if (raw.length !== (stride + 1) * height) throw Error('Invalid PNG data length');
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)], row = y * stride;
    for (let x = 0; x < stride; x++) {
      const left = x >= 4 ? pixels[row + x - 4] : 0, up = y ? pixels[row + x - stride] : 0, upperLeft = y && x >= 4 ? pixels[row + x - stride - 4] : 0;
      let predictor = 0;
      if (filter === 1) predictor = left;
      else if (filter === 2) predictor = up;
      else if (filter === 3) predictor = Math.floor((left + up) / 2);
      else if (filter === 4) {
        const p = left + up - upperLeft, a = Math.abs(p - left), b = Math.abs(p - up), c = Math.abs(p - upperLeft);
        predictor = a <= b && a <= c ? left : b <= c ? up : upperLeft;
      } else if (filter !== 0) throw Error('Unknown PNG filter');
      pixels[row + x] = (raw[y * (stride + 1) + 1 + x] + predictor) & 255;
    }
  }
  return { width, height, pixels };
}
function encode(size, pixels) {
  const scan = Buffer.alloc((size * 4 + 1) * size);
  for (let y = 0; y < size; y++) pixels.copy(scan, y * (size * 4 + 1) + 1, y * size * 4, (y + 1) * size * 4);
  const header = Buffer.alloc(13); header.writeUInt32BE(size); header.writeUInt32BE(size, 4); header[8] = 8; header[9] = 6;
  return Buffer.concat([signature, chunk('IHDR', header), chunk('IDAT', deflateSync(scan)), chunk('IEND', Buffer.alloc(0))]);
}
const source = decode(assets + 'avatar-cut.png');
function render(size, attention = false) {
  const pixels = Buffer.alloc(size * size * 4);
  const scale = size / Math.max(source.width, source.height);
  const width = Math.max(1, Math.round(source.width * scale)), height = Math.max(1, Math.round(source.height * scale));
  const left = Math.floor((size - width) / 2), top = Math.floor((size - height) / 2);
  for (let y = 0; y < height; y++) for (let x = 0; x < width; x++) {
    const sx = Math.floor(x * source.width / width), sy = Math.floor(y * source.height / height);
    source.pixels.copy(pixels, ((y + top) * size + x + left) * 4, (sy * source.width + sx) * 4, (sy * source.width + sx) * 4 + 4);
  }
  if (attention) {
    const flag = ['111111111', '111111111', '110111101', '110111111', '110111101', '110111111', '110000000', '110000000', '110000000'];
    for (let y = 0; y < flag.length; y++) for (let x = 0; x < flag[y].length; x++) {
      if (flag[y][x] === '1') {
        const i = ((y + 1) * size + x + size - 10) * 4;
        pixels[i] = 255; pixels[i + 1] = 179; pixels[i + 2] = 63; pixels[i + 3] = 255;
      }
    }
  }
  return encode(size, pixels);
}
// Icon generation is opt-in: the normal asset copy must not rewrite Tauri icons.
if (process.argv.includes('--icons')) {
mkdirSync(icons, { recursive: true });
for (const [file, size, attention] of [['32x32.png', 32], ['128x128.png', 128], ['128x128@2x.png', 256], ['icon.png', 512], ['tray.png', 32], ['tray-attention.png', 32, true]]) {
  writeFileSync(icons + file, render(size, attention));
}
const sizes = [16, 32, 48, 256], images = sizes.map(size => render(size));
const directory = Buffer.alloc(6 + sizes.length * 16);
directory.writeUInt16LE(1, 2); directory.writeUInt16LE(sizes.length, 4);
let offset = directory.length;
images.forEach((image, index) => {
  const entry = 6 + index * 16, size = sizes[index];
  directory[entry] = size === 256 ? 0 : size; directory[entry + 1] = directory[entry];
  directory.writeUInt16LE(1, entry + 4); directory.writeUInt16LE(32, entry + 6);
  directory.writeUInt32LE(image.length, entry + 8); directory.writeUInt32LE(offset, entry + 12);
  offset += image.length;
});
writeFileSync(icons + 'icon.ico', Buffer.concat([directory, ...images]));
}
mkdirSync(distAssets, { recursive: true });
for (const name of ['avatar-cut.png', 'gentleman-cut.png', 'avatar-base.png', 'avatar-jaw.png', 'avatar-mouth-open.png', 'gentleman-eyes.png', 'gentleman-moustache.png']) copyFileSync(assets + name, distAssets + name);
console.log('Copied 7 avatar assets.' + (process.argv.includes('--icons') ? ' Generated 6 PNG icons and ICO.' : ''));
