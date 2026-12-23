const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const window = {};
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname, '../dist/comic.js'), 'utf8'), {window});
const render = window.Comic.renderMarkdown;
const files = ['faro.png', 'faro.pdf', 'faro.docx', 'costa.xlsx'].map(name => ({name}));
const example = `Aquí tienes los archivos en la conversación:
- [🖼 Imagen del faro](creaciones-3/faro.png)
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
console.log('markdown links passed');
