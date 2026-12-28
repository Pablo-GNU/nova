import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mkdtemp, mkdir, writeFile, readFile, readdir, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import path from 'node:path';
import { build } from '../build.mjs';

const original = '<!doctype html>\n<html lang="es"><head><title>Nova</title><link rel="stylesheet" href="app.css"><script src="app.js" defer></script></head><body><img src="assets/a.png"></body></html>';
async function fixture(t) {
  const root = await mkdtemp(path.join(tmpdir(), 'nova-pwa-build-'));
  t.after(() => rm(root, {recursive:true, force:true}));
  const source = path.join(root, 'source'); await mkdir(path.join(source, 'assets'), {recursive:true});
  await writeFile(path.join(source, 'index.html'), original);
  await writeFile(path.join(source, 'app.css'), '.art{background:url(assets/a.png)}');
  await writeFile(path.join(source, 'app.js'), 'const avatar = "assets/b.png";');
  await writeFile(path.join(source, 'assets/a.png'), 'a'); await writeFile(path.join(source, 'assets/b.png'), 'b');
  return {root, source};
}
test('build copies dependencies, makes safe HTML and deterministic manifest', async t => {
  const {root, source} = await fixture(t);
  const first = path.join(root, 'one'), second = path.join(root, 'two');
  await build(source, first); await build(source, second);
  const html = await readFile(path.join(first, 'index.html'), 'utf8');
  assert.match(html, /<html lang="es">/);
  assert.match(html, /href="\/manifest.webmanifest"/);
  assert.match(html, /<script src="\/shim.js"><\/script><script src="\/pair.js" defer><\/script><script src="\/audio.js" defer><\/script><script src="\/notify.js" defer><\/script><script src="\/progress.js" defer><\/script><script src="\/app.js" defer>/);
  for (const name of ['pair.css', 'audio.css', 'notify.css', 'pwa.css', 'shim.js', 'pair.js', 'audio.js', 'notify.js', 'progress.js']) {
    assert.equal(html.split(`"/${name}"`).length - 1, 1, name);
    assert.ok((await readFile(path.join(first, name))) instanceof Buffer);
  }
  assert.doesNotMatch(html, /\s(?:style|on\w+)\s*=/i);
  assert.doesNotMatch(html, /<style\b|<script(?!\s+src=)/i);
  const list = JSON.parse(await readFile(path.join(first, 'files.json'), 'utf8'));
  assert.deepEqual(list.map(x => x.path), [...list.map(x => x.path)].sort());
  for (const entry of list) assert.deepEqual(await readFile(path.join(first, entry.file)), await readFile(path.join(second, entry.file)));
  assert.deepEqual(await readFile(path.join(first,'files.json')), await readFile(path.join(second,'files.json')));
  for (const file of ['app.css','app.js','assets/a.png','assets/b.png','shim.js','pair.js','pair.css','audio.js','audio.css','audio-worklet.js','notify.css','notify.js','pwa.css','progress.js','index.html']) assert.ok(list.some(x => x.file === file), file);
});
test('real control index keeps script order, has no inline code, and references emitted files', async t => {
  const root = await mkdtemp(path.join(tmpdir(), 'nova-pwa-real-'));
  t.after(() => rm(root, {recursive:true, force:true}));
  const source = path.resolve(path.dirname(new URL(import.meta.url).pathname), '../../nova-control/dist');
  const entries = await build(source, root);
  const originalHtml = await readFile(path.join(source, 'index.html'), 'utf8');
  const html = await readFile(path.join(root, 'index.html'), 'utf8');
  assert.doesNotMatch(html, /\s(?:style|on\w+)\s*=|<style\b|<script(?!\s+src=)/i);
  const scripts = s => [...s.matchAll(/<script\s+src="\/?([^"]+)"/g)].map(m => m[1]);
  assert.deepEqual(scripts(html), ['shim.js', 'pair.js', 'audio.js', 'notify.js', 'progress.js', ...scripts(originalHtml)]);
  const external = new Set(['/manifest.webmanifest','/apple-touch-icon.png']);
  for (const [, address] of html.matchAll(/\b(?:src|href)="([^"]+)"/g)) {
    assert.ok(address.startsWith('/'), address);
    assert.ok(external.has(address) || entries.some(entry => entry.path === address), address);
  }
});
test('missing or unsafe dependencies are errors', async t => {
  const {root, source} = await fixture(t);
  await writeFile(path.join(source, 'index.html'), original.replace('app.css','missing.css'));
  await assert.rejects(build(source, path.join(root, 'out')));
  await writeFile(path.join(source, 'index.html'), original.replace('app.css','../app.css'));
  await assert.rejects(build(source, path.join(root, 'out2')));
});
