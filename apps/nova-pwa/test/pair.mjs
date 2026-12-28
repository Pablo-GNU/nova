import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const source = readFileSync(new URL('../pair.js', import.meta.url), 'utf8');
class Element {
  constructor(tag, doc) { this.tagName = tag; this.doc = doc; this.children = []; this.attributes = {}; this.listeners = {}; this.value = ''; this.textContent = ''; this.disabled = false; this.hidden = false; }
  appendChild(node) { this.children.push(node); node.parentNode = this; return node; }
  remove() { if (this.parentNode) this.parentNode.children = this.parentNode.children.filter(x => x !== this); }
  setAttribute(k, v) { this.attributes[k] = String(v); }
  addEventListener(k, fn) { this.listeners[k] = fn; }
  fire(k) { return this.listeners[k]?.({preventDefault() {}}); }
  focus() { this.doc.activeElement = this; }
  setSelectionRange(start, end) { this.selectionStart = start; this.selectionEnd = end; }
}
function setup({installed = true, iphone = true, fetcher, bodyText = ''} = {}) {
  const document = { createElement(tag) { return new Element(tag, document); } };
  document.body = new Element('body', document); document.body.textContent = bodyText;
  let reloads = 0;
  const window = { novaPwa: {}, navigator: { userAgent: iphone ? 'iPhone' : 'Android', standalone: false }, matchMedia: () => ({matches: installed}), location: {reload() { reloads++; }} };
  const calls = [];
  const fetch = (...args) => { calls.push(args); return fetcher ? fetcher(...args) : Promise.resolve({ok:true, json:async () => ({paired:true})}); };
  vm.runInNewContext(source, {window, document, navigator: window.navigator, fetch});
  const all = () => { const result = []; function visit(e) { result.push(e); e.children.forEach(visit); } visit(document.body); return result; };
  const text = s => all().find(e => e.textContent === s);
  const id = s => all().find(e => e.id === s);
  return {window, document, calls, all, text, id, reloads: () => reloads};
}
const tick = () => new Promise(resolve => setImmediate(resolve));
function fill(s) { const code = s.id('nova-pair-code'); code.value = '23456789AB'; code.selectionStart = 10; code.fire('input'); return code; }

test('formatting table and caret', () => {
  const s = setup(); const format = s.window.novaPwa.pairing.format;
  for (const [input, expected] of [['abcde','ABCDE'], ['23 45 6789 ab','23456-789AB'], ['23456-789AB','23456-789AB'], ['01ILO!234','234'], ['23456789ABCDEFG','23456-789AB'], [' 23-45 67/89 ab ','23456-789AB']]) assert.equal(format(input), expected);
  s.window.novaPwa.onUnpaired(); const code = fill(s); code.value = '234!56-789AB'; code.selectionStart = 4; code.fire('input'); assert.equal(code.value, '23456-789AB'); assert.equal(code.selectionStart, 3);
});
test('installed and browser screens, labels, replacement', () => {
  const s = setup({installed:false}); s.window.novaPwa.onUnpaired();
  for (const t of ['Vincula este iPhone','Pulsa Compartir','Elige Añadir a pantalla de inicio','Abre Nova desde el icono nuevo','Hazlo antes de vincular: la app instalada no comparte la sesión con Safari.']) assert.ok(s.text(t));
  assert.equal(s.id('nova-pair-code'), undefined); s.text('Vincular aquí de todos modos').fire('click');
  for (const [label, id] of [['Código','nova-pair-code'], ['Nombre','nova-pair-name']]) assert.equal(s.text(label).attributes.for, id);
  assert.equal(s.id('nova-pair-name').value, 'iPhone'); assert.equal(s.text('Vincular').disabled, true); fill(s); assert.equal(s.text('Vincular').disabled, false);
  s.id('nova-pair-name').value = ' '; s.id('nova-pair-name').fire('input'); assert.equal(s.text('Vincular').disabled, true);
  const other = setup({iphone:false}); other.window.novaPwa.onUnpaired(); assert.ok(other.text('Vincula este dispositivo')); assert.ok(other.id('nova-pair-code'));
  other.window.novaPwa.onReplaced(); assert.ok(other.text('Nova está abierta en otra ventana')); other.text('Usar aquí').fire('click'); assert.equal(other.reloads(), 1);
});
test('request, double submit and success', async () => {
  let finish; const s = setup({fetcher: url => url === '/api/session' ? Promise.resolve({ok:true,json:async()=>({paired:true})}) : new Promise(resolve => { finish = resolve; })});
  s.window.novaPwa.onUnpaired(); fill(s); const form = s.all().find(e => e.tagName === 'form'); form.fire('submit'); form.fire('submit');
  assert.equal(s.text('Vinculando…').disabled, true); const posts = s.calls.filter(x => x[0] === '/api/pair'); assert.equal(posts.length, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(posts[0][1])), {method:'POST', credentials:'same-origin', headers:{'Content-Type':'application/json'}, body:JSON.stringify({code:'23456-789AB',name:'iPhone'})});
  finish({ok:true,status:200}); await tick(); assert.equal(s.reloads(), 1);
});
test('error responses and network errors', async () => {
  for (const [error, message, clears] of [['wrong_code','Ese código no es correcto. Revísalo.',false], ['expired','El código ha caducado. Pide otro.',true], ['no_code','No hay ningún código activo. Pide uno en el PC.',true], ['too_many','Demasiados intentos. Pide un código nuevo.',true], ['other','Nova no está disponible ahora. Inténtalo de nuevo.',false], ['network','Nova no está disponible ahora. Inténtalo de nuevo.',false], ['503','Nova no está disponible ahora. Inténtalo de nuevo.',false]]) {
    const s = setup({fetcher: url => url === '/api/session' ? Promise.resolve({ok:true,json:async()=>({paired:true})}) : error === 'network' ? Promise.reject(Error()) : Promise.resolve({ok:false,status:error === '503' ? 503 : 400,json:async()=>({error})})});
    s.window.novaPwa.onUnpaired(); const code = fill(s); s.all().find(e => e.tagName === 'form').fire('submit'); await tick(); assert.equal(s.text(message).attributes.role, 'alert'); assert.equal(code.value, clears ? '' : '23456-789AB'); assert.equal(s.document.activeElement, code);
  }
});
test('late shim terminal and source restrictions', async () => {
  const s = setup({bodyText:'Nova está abierta en otra ventana'}); assert.ok(s.text('Nova está abierta en otra ventana')); assert.ok(s.text('Usar aquí'));
  const u = setup({fetcher: async () => ({ok:true,json:async()=>({paired:false})})}); await tick(); assert.ok(u.text('Vincula este iPhone')); assert.equal(u.calls[0][0], '/api/session');
  const css = readFileSync(new URL('../pair.css', import.meta.url), 'utf8');
  assert.doesNotMatch(source, /innerHTML|setAttribute\s*\(\s*['"]style|https?:\/\//i); assert.doesNotMatch(css, /https?:\/\//i);
});
