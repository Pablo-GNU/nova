import { readFileSync, writeFileSync } from 'node:fs';
import { inflateSync, deflateSync } from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { dirname, resolve } from 'node:path';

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

const icons = resolve(dirname(fileURLToPath(import.meta.url)), '../src-tauri/icons');
const source = decode(resolve(icons, 'icon.png'));
let minX = source.width, minY = source.height, maxX = -1, maxY = -1;
for (let y = 0; y < source.height; y++) for (let x = 0; x < source.width; x++) {
  if (source.pixels[(y * source.width + x) * 4 + 3]) {
    minX = Math.min(minX, x); maxX = Math.max(maxX, x);
    minY = Math.min(minY, y); maxY = Math.max(maxY, y);
  }
}
if (maxX < minX) throw Error('Empty avatar');
const sw = maxX - minX + 1, sh = maxY - minY + 1, size = 1024;
const scale = Math.min(size * 0.8 / sh, size * 0.8 / sw);
const width = Math.round(sw * scale), height = Math.round(sh * scale);
const left = Math.floor((size - width) / 2), top = Math.floor((size - height) / 2);
const pixels = Buffer.alloc(size * size * 4);
for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
  const i = (y * size + x) * 4;
  // Match .frame's 12px radial dot grid and panel colors in app.css.
  const distance = Math.hypot((x % 12) - 6, (y % 12) - 6);
  const dot = Math.max(0, Math.min(1, (1.5 - distance) / 0.5));
  const panel = [0x26, 0x18, 0x3d], dotColor = [0x58, 0x3b, 0x77];
  for (let c = 0; c < 3; c++) pixels[i + c] = Math.round(panel[c] * (1 - dot) + dotColor[c] * dot);
  pixels[i + 3] = 255;
  if (x >= left && x < left + width && y >= top && y < top + height) {
    const sx = minX + Math.floor((x - left) * sw / width);
    const sy = minY + Math.floor((y - top) * sh / height);
    const j = (sy * source.width + sx) * 4, alpha = source.pixels[j + 3] / 255;
    for (let c = 0; c < 3; c++) pixels[i + c] = Math.round(source.pixels[j + c] * alpha + pixels[i + c] * (1 - alpha));
  }
}
writeFileSync(resolve(icons, 'ios-source.png'), encode(size, pixels));
