import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

test('upload progress displays safe accessible progress and temporary failure', () => {
  const elements = [], timers = new Map(); let listener, next = 0;
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.attributes = {}; this.style = {}; elements.push(this); }
    append(...nodes) { this.children.push(...nodes); }
    setAttribute(k, v) { this.attributes[k] = String(v); }
    remove() { this.removed = true; }
  }
  const box = new Element('box'), parent = {insertBefore(node, ref) { assert.equal(ref, box); this.node = node; }}; box.parentNode = parent;
  const document = {createElement: tag => new Element(tag), getElementById: id => id === 'chat-form' ? box : null};
  const window = {__TAURI__:{event:{listen: (_name, fn) => { listener = fn; }}}};
  vm.runInNewContext(readFileSync(new URL('../progress.js', import.meta.url), 'utf8'), {window, document, setTimeout: fn => { timers.set(++next, fn); return next; }, clearTimeout: id => timers.delete(id)});
  listener({payload:{name:'<foto>', sent:5, total:10}});
  assert.ok(elements.some(e => e.textContent === '<foto> · 50%'));
  const bar = elements.find(e => e.attributes.role === 'progressbar');
  assert.equal(bar.attributes['aria-valuenow'], '50');
  listener({payload:{name:'<foto>', sent:5, total:10, state:'failed'}});
  assert.ok(elements.some(e => e.textContent === 'No se pudo subir <foto>.'));
  assert.equal(timers.size, 1); [...timers.values()][0](); assert.equal(parent.node.removed, true);
});
