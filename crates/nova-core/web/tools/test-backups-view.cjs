const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const root = path.join(__dirname, '..');
function harness() {
  let document;
  class Node {
    constructor(tag) { this.tagName = tag.toUpperCase(); this.children = []; this.listeners = {}; this.value = ''; this.checked = false; this.textContent = ''; }
    append(...nodes) { for (const n of nodes) { n.remove(); n.parent = this; this.children.push(n); } }
    remove() { if (this.parent) this.parent.children = this.parent.children.filter(n => n !== this); this.parent = null; }
    replaceChildren(...nodes) { for (const n of this.children) n.parent = null; this.children = []; this.append(...nodes); }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    setAttribute(k, v) { this[k] = v; }
    focus() { document.activeElement = this; }
    all(tag) { return this.children.flatMap(n => [...(n.tagName === tag.toUpperCase() ? [n] : []), ...n.all(tag)]); }
  }
  document = { createElement: tag => new Node(tag), activeElement: null };
  const element = (tag, text, cls) => { const n = new Node(tag); n.textContent = text || ''; n.className = cls || ''; return n; };
  const card = (title, detail) => { const n = element('section'); n.append(element('h2', title), element('p', detail)); return n; };
  const button = (text, fn) => { const n = element('button', text); n.type = 'button'; n.addEventListener('click', fn); return n; };
  const calls = [], announcements = [], page = new Node('main');
  const flow = Object.fromEntries(['open', 'run', 'askDelete', 'confirmDelete', 'cancelDelete', 'setPassphrase'].map(name => [name, (...args) => { calls.push([name, ...args]); return Promise.resolve(); }]));
  const source = fs.readFileSync(path.join(root, 'backups.js'), 'utf8').replace(/^export /gm, '') + '\n' + fs.readFileSync(path.join(root, 'backups-view.js'), 'utf8').replace(/^import .*;\n/gm, '').replace(/^export /gm, '') + '\ncreateBackupsView';
  const create = vm.runInNewContext(source, { document, Intl, Date, encodeURIComponent });
  const view = create({ page, element, card, button, flow, speech: value => announcements.push(value), now: () => 1700000000000 });
  return { page, flow, calls, announcements, document, render: view.render };
}
const state = (data, extra = {}) => ({ loading: false, data, message: null, error: null, busy: null, confirming: null, ...extra });
const item = file => ({ file, at: 1700000000, bytes: 2048, automatic: true });
const data = (items = [item('a'), item('b')]) => ({ configured: true, running: false, items, lastOk: null });
const find = (page, tag, text) => page.all(tag).find(n => n.textContent === text);
test('loading, retry, and setup', () => {
  const h = harness(); h.render(state(null, { loading: true }));
  assert.equal(h.announcements.at(-1).detail, 'Mirando las copias…');
  h.render(state(null, { error: 'Error' })); assert.ok(find(h.page, 'p', 'Error'));
  find(h.page, 'button', 'Reintentar').listeners.click(); assert.equal(h.calls[0][0], 'open');
  h.render(state({ configured: false })); assert.equal(h.page.all('form').length, 1);
  assert.equal(h.announcements.at(-1).detail, 'Todavía no están activadas.');
  assert.equal(h.page.all('input').length, 4); assert.equal(h.page.all('label').length, 4);
  const account = h.page.all('input')[0]; assert.equal(account.type, 'password'); assert.equal(account.autocomplete, 'current-password'); assert.equal(account.parent.textContent, 'Tu contraseña de esta web');
});
test('poll preserves form, details and focus; running and warnings update', () => {
  const h = harness(); h.render(state(data())); const details = h.page.all('details')[0]; details.open = true;
  const input = h.page.all('input')[0]; input.value = 'typed'; input.focus(); const row = h.page.all('div').find(n => n.className === 'backup-row');
  h.render(state({ ...data(), running: true, lastFailure: { message: 'fallo' }, lastOk: { ...item('a'), warnings: ['aviso'] } }));
  assert.equal(h.page.all('details')[0], details); assert.equal(details.open, true); assert.equal(input.value, 'typed'); assert.equal(h.document.activeElement, input);
  assert.equal(h.page.all('div').find(n => n.className === 'backup-row'), row);
  assert.equal(find(h.page, 'button', 'Haciendo la copia…').disabled, true);
  assert.ok(h.page.all('p').some(n => n.className === 'backup-alert' && n.role === 'alert'));
  assert.ok(find(h.page, 'p', 'aviso'));
});
test('downloads and delete confirmation, cancellation and single copy', () => {
  const h = harness(); h.render(state(data([item('a ?'), item('b')])));
  const link = h.page.all('a')[0]; assert.equal(link.href, '/api/backups/download?file=a%20%3F'); assert.equal(link.download, 'a ?');
  find(h.page, 'button', 'Borrar').listeners.click(); assert.deepEqual(h.calls[0], ['askDelete', 'a ?']);
  h.render(state(data([item('a ?'), item('b')]), { confirming: 'a ?' }));
  const cancel = find(h.page, 'button', 'Cancelar'); assert.equal(h.document.activeElement, cancel); cancel.listeners.click(); assert.equal(h.calls.at(-1)[0], 'cancelDelete');
  h.render(state(data([item('a ?'), item('b')]), { confirming: 'a ?' }));
  const row = h.page.all('div').find(n => n.className === 'backup-row'); find(row, 'button', 'Borrar').listeners.click(); assert.equal(h.calls.at(-1)[0], 'confirmDelete');
  h.render(state(data([item('a')]))); assert.equal(find(h.page, 'button', 'Borrar').disabled, true); assert.ok(find(h.page, 'p', 'No se puede borrar la única copia.'));
});
test('password submission keeps errors and clears success, busy ignores submit', async () => {
  const h = harness(); h.render(state({ configured: false })); const form = h.page.all('form')[0]; const inputs = form.all('input');
  inputs[0].value = 'account'; inputs[1].value = 'password'; inputs[2].value = 'password'; inputs[3].checked = true;
  h.flow.setPassphrase = async () => { h.render(state({ configured: false }, { error: 'bad' })); };
  await form.listeners.submit({ preventDefault() {} }); assert.equal(inputs[0].value, 'account'); assert.ok(find(form, 'p', 'bad'));
  h.flow.setPassphrase = async args => { assert.equal(args.account, 'account'); assert.equal(args.next, 'password'); assert.equal(args.saved, true); h.render(state({ configured: false })); };
  await form.listeners.submit({ preventDefault() {} }); assert.equal(inputs[0].value, ''); assert.equal(inputs[1].value, ''); assert.equal(inputs[2].value, ''); assert.equal(inputs[3].checked, false);
  h.render(state({ configured: false }, { busy: 'passphrase' })); assert.equal(form.all('button')[0].disabled, true);
  await form.listeners.submit({ preventDefault() {} });
});
test('read errors take precedence over old messages in speech', () => {
  const h = harness(); h.render(state(data(), { message: 'old', error: 'read failed' }));
  assert.equal(h.announcements.at(-1).detail, 'read failed');
});
test('backup presentation and accessible controls', () => {
  const h = harness();
  for (const value of [{ configured: false }, data()]) {
    h.render(state(value));
    const note = h.page.all('p').find(n => n.textContent.startsWith('No incluyen los archivos'));
    assert.equal(note.parent, h.page.children[0]); assert.equal(note.className, 'muted');
    const form = h.page.all('form')[0];
    const next = form.all('input').find(n => n.autocomplete === 'new-password');
    const hint = find(form, 'p', 'Mínimo 12 caracteres.');
    assert.equal(next['aria-describedby'], hint.id);
    const checkbox = form.all('input').find(n => n.type === 'checkbox');
    assert.equal(checkbox.parent.children[0], checkbox);
  }
  const row = h.page.all('div').find(n => n.className === 'backup-row');
  assert.match(row.all('p')[0].textContent, /^Hoy /);
  assert.equal(find(row, 'button', 'Borrar').className, 'secondary');
  h.render(state(data(), { confirming: 'a' }));
  assert.notEqual(find(h.page.all('div').find(n => n.className === 'backup-row'), 'button', 'Borrar').className, 'secondary');
  h.render(state(data([{ ...item('yesterday'), at: 1699913600 }])));
  assert.match(h.page.all('div').find(n => n.className === 'backup-row').all('p')[0].textContent, /^Ayer /);
});
test('backup mobile and disclosure styles', () => {
  const css = fs.readFileSync(path.join(root, 'app.css'), 'utf8');
  assert.match(css, /summary::before\s*\{[^}]*▸/);
  assert.match(css, /details\.backup-change\[open\] summary::before\s*\{[^}]*▾/);
  assert.match(css, /summary:focus-visible\s*\{[^}]*outline/);
  assert.match(css, /label:has\(input\[type=checkbox\]\)\s*\{[^}]*min-height:\s*44px/);
  assert.doesNotMatch(css, /\.backup-row \.backup-download\{justify-self:start\}/);
});
test('source does not use innerHTML', () => { assert.doesNotMatch(fs.readFileSync(path.join(root, 'backups-view.js'), 'utf8'), /innerHTML/); });
