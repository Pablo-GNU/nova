const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const dist = path.join(__dirname, '../dist');
const files = fs.readdirSync(dist);
const required = {autocomplete:'off', autocorrect:'off', autocapitalize:'off', spellcheck:'false'};
function attrs(tag) {
  return Object.fromEntries([...tag.matchAll(/([\w-]+)(?:\s*=\s*["']([^"']*)["'])?/g)].slice(1).map(m => [m[1].toLowerCase(), m[2] ?? '']));
}
let textInputs = 0;
for (const file of files.filter(f => f.endsWith('.html'))) {
  const html = fs.readFileSync(path.join(dist, file), 'utf8');
  for (const [tag] of html.matchAll(/<form\b[^>]*>/gi)) {
    const a = attrs(tag);
    assert.equal(a.autocomplete, 'off', `${file}: form autocomplete`);
    assert.ok('novalidate' in a, `${file}: form novalidate`);
  }
  for (const [tag] of html.matchAll(/<(?:input|textarea)\b[^>]*>/gi)) {
    const a = attrs(tag);
    if (/^<input/i.test(tag) && a.type && !['text','search','email','url','tel','password'].includes(a.type.toLowerCase())) continue;
    textInputs++;
    for (const [name, value] of Object.entries(required)) assert.equal(a[name], name === 'autocomplete' && a.id === 'secret-value' ? 'new-password' : value, `${file}: ${tag} ${name}`);
    assert.ok(!('name' in a), `${file}: text inputs must be nameless`);
    if (a.id === 'settings-location') assert.equal(a.placeholder, 'Ciudad, país');
    else if (a['aria-label'] === 'Ruta de destino') assert.equal(a.placeholder, 'Vacío = carpeta Nova/Recibidos');
    else if (a['aria-label'] === 'Nota para el agente') assert.equal(a.placeholder, 'Nota para el agente (opcional)');
    else assert.ok(!('placeholder' in a), `${file}: no visible placeholder`);
    assert.ok(['Ubicación por defecto', 'Mensaje para Nova', 'Respuesta', 'Dirección alternativa del core', 'Nombre de la tarea', 'Instrucción de la tarea', 'Cron de la tarea', 'Nombre de la cuenta', 'Dirección de correo', 'Servidor IMAP', 'Servidor SMTP', 'Usuario de correo', 'Contraseña de aplicación', 'Nombre del servidor MCP', 'Descripción del servidor MCP', 'Programa MCP', 'Argumentos MCP', 'URL MCP', 'Entrada MCP', 'Valor secreto MCP', 'Nombre del secreto', 'Valor del secreto', 'Destinos del secreto', 'Ruta de destino', 'Nota para el agente', 'Nombre del horario', 'Desde, formato 24 horas', 'Hasta, formato 24 horas', 'Nombre del grupo'].includes(a['aria-label']), `${file}: accessible text input label`);
  }
}
assert.ok(textInputs >= 2, 'both message inputs are scanned');
// Require text controls to be declared in HTML, so dynamically-created controls cannot bypass this check.
for (const file of files.filter(f => f.endsWith('.js'))) {
  const js = fs.readFileSync(path.join(dist, file), 'utf8');
  for (const match of js.matchAll(/\bcreateElement(?:NS)?\s*\(([^)]*)\)/g)) {
    const args = match[1];
    const tag = /(?:^|,)\s*(['"])([\w-]+)\1\s*$/.exec(args);
    assert.ok(tag, `${file}: dynamic element name requires review: ${args}`);
    assert.ok(!/^(input|textarea|form)$/i.test(tag[2]) || (file === 'task-editor.js' && /^(input|textarea)$/i.test(tag[2])) || ((file === 'question-card.js' || file === 'voice-groups.js') && /^input$/i.test(tag[2])), `${file}: declare text controls and forms in HTML`);
  }
  assert.doesNotMatch(js, /<(?:input|textarea|form)\b/i, `${file}: embedded form controls require review`);
  if (file === 'task-editor.js' || file === 'question-card.js' || file === 'voice-groups.js') {
    assert.match(js, /autocomplete:'off',autocorrect:'off',autocapitalize:'off',spellcheck:'false'/);
    assert.match(js, file === 'task-editor.js' ? /setAttribute\('aria-label',label\)/ : file === 'question-card.js' ? /setAttribute\('aria-label','Tu respuesta'\)/ : /setAttribute\('aria-label','Nombre del grupo'\)/);
  }
}
const css = fs.readFileSync(path.join(dist, 'app.css'), 'utf8');
assert.doesNotMatch(css, /(?:^|[},])\s*input\s*\{[^}]*cursor\s*:\s*text\s*!important/m, 'do not give non-text inputs an I-beam cursor');
assert.doesNotMatch(css, /(?:^|[},])\s*(?:textarea\s*,\s*)?input\s*\{[^}]*cursor\s*:\s*text\s*!important/m, 'do not give switches an I-beam cursor');
assert.match(css, /\.settings-switch\s*\{[^}]*cursor\s*:\s*pointer\s*!important/, 'switches use a pointer');
console.log(`no-browser input structure passed (${textInputs} text controls)`);
