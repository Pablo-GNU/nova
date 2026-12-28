import { readFile, mkdir, writeFile } from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const types = {'.html':'text/html; charset=utf-8', '.js':'text/javascript; charset=utf-8', '.css':'text/css; charset=utf-8', '.png':'image/png', '.jpg':'image/jpeg', '.jpeg':'image/jpeg', '.webp':'image/webp', '.svg':'image/svg+xml', '.gif':'image/gif'};
function safe(name) {
  if (!name || name.startsWith('/') || name.includes('..') || name.includes('\\') || /[?#:]/.test(name) || !/^[\w./-]+$/.test(name)) throw new Error(`Dirección no válida: ${name}`);
  return name;
}
function replaceOnce(text, needle, replacement) {
  const at = text.indexOf(needle);
  if (at < 0 || text.indexOf(needle, at + needle.length) !== -1) throw new Error(`No se encontró una única marca: ${needle}`);
  return text.slice(0, at) + replacement + text.slice(at + needle.length);
}
export async function build(source, target) {
  let html = await readFile(path.join(source, 'index.html'), 'utf8');
  const dependencies = new Set();
  for (const tag of html.matchAll(/<(?:script|link)\b[^>]*>/gi)) {
    const attr = /\b(?:src|href)="([^"]+)"/i.exec(tag[0]);
    if (!attr) continue;
    if (/^<script\b/i.test(tag[0]) || /\brel="stylesheet"/i.test(tag[0])) dependencies.add(safe(attr[1]));
  }
  for (const attr of html.matchAll(/\b(?:src|href)="([^"]+)"/gi)) safe(attr[1]);
  const files = new Map();
  for (const name of dependencies) {
    const bytes = await readFile(path.join(source, name));
    files.set(name, bytes);
    const text = bytes.toString('utf8');
    for (const match of text.matchAll(/assets\/[\w./-]+/g)) dependencies.add(safe(match[0]));
  }
  for (const match of html.matchAll(/\b(?:src|href)="(assets\/[^"]+)"/gi)) dependencies.add(safe(match[1]));
  for (const name of dependencies) if (!files.has(name)) files.set(name, await readFile(path.join(source, name)));
  for (const name of ['shim.js', 'pair.js', 'pair.css', 'audio.js', 'audio.css', 'audio-worklet.js', 'notify.js', 'notify.css', 'progress.js', 'pwa.css']) {
    try { files.set(name, await readFile(path.join(here, name))); }
    catch (error) {
      if (error.code !== 'ENOENT' || name === 'shim.js') throw error;
      files.set(name, Buffer.alloc(0));
      console.warn(`Archivo ausente, se copia vacío: ${name}`);
    }
  }
  const head = '<link rel="manifest" href="/manifest.webmanifest"><link rel="apple-touch-icon" href="/apple-touch-icon.png"><meta name="theme-color" content="#f6ead1"><meta name="apple-mobile-web-app-capable" content="yes"><meta name="apple-mobile-web-app-status-bar-style" content="default"><link rel="stylesheet" href="/pair.css"><link rel="stylesheet" href="/audio.css"><link rel="stylesheet" href="/notify.css"><link rel="stylesheet" href="/pwa.css">';
  html = html.replace(/\b(src|href)="([^"]+)"/gi, (_, attr, value) => `${attr}="/${safe(value)}"`);
  html = replaceOnce(html, '<title>Nova</title>', '<title>Nova</title>' + head);
  const firstScript = html.indexOf('<script');
  if (firstScript < 0) throw new Error('No se encontró el primer script');
  html = html.slice(0, firstScript) + '<script src="/shim.js"></script><script src="/pair.js" defer></script><script src="/audio.js" defer></script><script src="/notify.js" defer></script><script src="/progress.js" defer></script>' + html.slice(firstScript);
  files.set('index.html', Buffer.from(html));
  const entries = [...files.keys()].sort().map(file => {
    const type = types[path.extname(file).toLowerCase()];
    if (!type) throw new Error(`Tipo no reconocido: ${file}`);
    return {path:'/' + file, file, type};
  });
  await mkdir(target, {recursive:true});
  for (const entry of entries) {
    const destination = path.join(target, entry.file);
    await mkdir(path.dirname(destination), {recursive:true});
    await writeFile(destination, files.get(entry.file));
  }
  await writeFile(path.join(target, 'files.json'), JSON.stringify(entries, null, 2) + '\n');
  return entries;
}
if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const source = path.resolve(here, '../nova-control/dist');
  const target = process.argv[2] ? path.resolve(process.argv[2]) : path.join(here, 'dist');
  build(source, target).then(entries => console.log(JSON.stringify(entries, null, 2))).catch(error => { console.error(error.message); process.exitCode = 1; });
}
