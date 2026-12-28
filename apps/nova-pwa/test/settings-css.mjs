import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

// Parse the direct settings children so positional selectors fail if the shared page changes.
function children(html, id) {
  const start = html.indexOf(`<section id="${id}"`);
  assert.notEqual(start, -1, id);
  const source = html.slice(start), result = []; let depth = 0, current;
  const voids = new Set(['input', 'img', 'br', 'meta', 'link', 'hr']);
  for (const match of source.matchAll(/<\/?([\w-]+)\b[^>]*>/g)) {
    const token = match[0], tag = match[1].toLowerCase(), closing = token.startsWith('</');
    if (closing) {
      depth--;
      if (depth === 1 && current) { current.html = source.slice(current.start, match.index + token.length); result.push(current); current = null; }
      if (depth === 0) break;
    } else {
      if (depth === 1) current = {start:match.index, tag};
      if (!voids.has(tag) && !token.endsWith('/>')) depth++;
      else if (depth === 1 && current) { current.html = token; result.push(current); current = null; }
    }
  }
  return result;
}
test('PWA hidden settings selectors match their intended shared page elements', () => {
  const css = readFileSync(new URL('../pwa.css', import.meta.url), 'utf8');
  const html = readFileSync(new URL('../../nova-control/dist/index.html', import.meta.url), 'utf8');
  const expected = [
    ['general',1,'settings-core-alternative'], ['general',2,'Úsala para conectar'], ['general',3,'settings-core-alternative-save'], ['general',4,'Reinicia la aplicación'],
    ['voice',2,'settings-input'], ['voice',3,'settings-output'], ['voice',4,'settings-refresh-devices'], ['voice',9,'Se aplica a la próxima grabación']
  ];
  for (const [panel, index, marker] of expected) {
    const selector = `#settings-panel-${panel} > :nth-child(${index})`;
    assert.ok(css.includes(selector), selector); const node = children(html, `settings-panel-${panel}`)[index - 1];
    assert.ok(node, selector); assert.ok(node.html.includes(marker), `${selector}: ${marker}`);
  }
  assert.match(css, /#settings-panel-general[\s\S]*?display:\s*none\s*!important/);
});
