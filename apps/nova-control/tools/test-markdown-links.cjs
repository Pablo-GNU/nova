const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const window = {};
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname, '../dist/comic.js'), 'utf8'), {window});
const render = window.Comic.renderMarkdown;
const files = ['faro.png', 'faro.pdf', 'faro.docx', 'costa.xlsx'].map(name => ({name}));
const example = `Aquí tienes los archivos en la conversación:
- [🖼️ Imagen del faro](creaciones-3/faro.png)
- [📄 Documento PDF](creaciones-3/faro.pdf)
- [📝 Documento Word](creaciones-3/faro.docx)
- [📊 Hoja de Excel](creaciones-3/costa.xlsx)

![El faro al atardecer](creaciones-3/faro.png)`;
const html = render(example, files);
assert.doesNotMatch(html, /\[|\]\(|!\[|\p{Extended_Pictographic}|\p{Variation_Selector}/u);
assert.equal((html.match(/class="file-link"/g) || []).length, 5);
assert.match(html, /data-file="faro.png"[^>]*> Imagen del faro<\/a>/);
assert.equal(render('[Ausente](other.pdf)', files), 'Ausente');
assert.equal(render('[peligro](javascript:alert)', files), 'peligro');
assert.doesNotMatch(render('[peligro](javascript:alert)', files), /href=/);
assert.equal(render('[web](https://example.com)', files), 'web (https://example.com)');
assert.equal(render('[🌐 web](HTTP://example.com/?a=1&b=<x>)', files), ' web (HTTP://example.com/?a=1&amp;b=&lt;x&gt;)');
assert.equal(render('[mail](mailto:a@example.com)', files), 'mail');
assert.doesNotMatch(render('[web](https://example.com)', files), /href=|<a\b/);
assert.equal(render('`[literal](faro.png)`', files), '<code>[literal](faro.png)</code>');
assert.equal(render('**bold** and *italic*', files), '<strong>bold</strong> and <em>italic</em>');
const sample = 'He creado los cuatro archivos sobre **Lago del Alba**.\n### 🖼️ Imagen\nLago del Alba\n\n[Descargar imagen PNG](montana/lago.png)\n### 📝 Word\nItinerario de dos días.';
const sampleHtml = render(sample, [{name: 'lago.png'}]);
assert.doesNotMatch(sampleHtml, /[\p{Extended_Pictographic}\uFE0E\uFE0F\u200D\u20E3#\[\]]/u);
assert.match(sampleHtml, /<h3>Imagen<\/h3>/);
assert.match(sampleHtml, /<h3>Word<\/h3>/);
assert.match(sampleHtml, /class="file-link"[^>]*>Descargar imagen PNG<\/a>/);
assert.equal(render('# 😀 Uno\n## 📝 Dos\n### 🖼️ Tres'), '<h1>Uno</h1><h2>Dos</h2><h3>Tres</h3>');
assert.equal(render('😀 Hola  🌟 mundo\n- 📝 **Texto 😀 final**\n| 🖼️ Nombre | Valor |\n| --- | --- |\n| 👩‍💻 Dato | 1️⃣ |'), 'Hola mundo<ul><li><strong>Texto final</strong></li></ul><table><thead><tr><th>Nombre </th><th> Valor </th></tr></thead><tbody><tr><td>Dato </td><td></td></tr></tbody></table>');
assert.equal(render('😀 `👩‍💻 1️⃣` y **📝 texto**'), '<code>👩‍💻 1️⃣</code> y <strong>texto</strong>');
assert.equal(render('sin cambios\n- elemento'), 'sin cambios<ul><li>elemento</li></ul>');
console.log('markdown links passed');
