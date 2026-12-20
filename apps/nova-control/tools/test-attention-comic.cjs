const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {mount} = require('../dist/attention.js');

class Element {
  constructor(tag = '') { this.tag = tag; this.children = []; this.handlers = {}; this.value = ''; this.textContent = ''; this.hidden = true; }
  addEventListener(type, cb) { this.handlers[type] = cb; }
  setAttribute(name, value) { this[name] = value; }
  append(...children) { this.children.push(...children); }
  replaceChildren(...children) { this.children = children; }
  focus() { doc.activeElement = this; }
  setSelectionRange(start, end, direction) { this.selectionStart = start; this.selectionEnd = end; this.selectionDirection = direction; }
}
const ids = ['attention-badge', 'attention-dialog', 'attention-close', 'attention-items', 'attention-status'];
const elements = Object.fromEntries(ids.map(id => [id, new Element()]));
const doc = {getElementById: id => elements[id], createElement: tag => new Element(tag), addEventListener() {}, activeElement: null};
function makeForm() {
  const form = new Element('form'), input = new Element('input'), button = new Element('button');
  button.textContent = 'Responder'; form.append(input, button);
  form.querySelector = selector => selector === 'input' ? input : button;
  return form;
}
elements['attention-free-text'] = {content:{firstElementChild:{cloneNode:makeForm}}};
(async () => {
  const sent = [], events = {};
  const item = {id: 1, kind:'needs_you', detail:'Pregunta', options:['Sí', 'Type your answer', {value:'Type your answer', label:'Otro'}]};
  await mount(doc, {list:async () => ({items:[item]}), answer:async (...args) => sent.push(args)}, async (type, cb) => { events[type] = cb; });
  elements['attention-badge'].handlers.click();
  const row = elements['attention-items'].children[0];
  const buttons = row.children.filter(child => child.tag === 'button');
  assert.deepEqual(buttons.map(button => button.textContent), ['Sí']);
  assert.match(buttons[0].className, /comic-button/);
  const form = row.children.find(child => child.tag === 'form');
  assert.ok(form, 'custom answer has a form');
  const input = form.querySelector('input'), submit = form.querySelector('button');
  assert.equal(input.placeholder, 'Escribe tu respuesta');
  assert.equal(submit.textContent, 'Responder');
  assert.match(submit.className, /comic-button/);
  input.value = ' mi respuesta '; input.focus(); input.setSelectionRange(1, 4, 'forward');
  events['attention-changed']({payload:{item:{id:2, kind:'needs_you', options:[{value:'other', label:'Type your answer'}]}}});
  const restored = elements['attention-items'].children[0].children.find(child => child.tag === 'form');
  const restoredInput = restored.querySelector('input');
  assert.equal(restoredInput.value, ' mi respuesta ');
  assert.equal(doc.activeElement, restoredInput);
  assert.deepEqual([restoredInput.selectionStart, restoredInput.selectionEnd, restoredInput.selectionDirection], [1, 4, 'forward']);
  const labelRow = elements['attention-items'].children[1];
  assert.equal(labelRow.children.filter(child => child.tag === 'button').length, 0);
  assert.ok(labelRow.children.some(child => child.tag === 'form'));
  restored.handlers.submit({preventDefault(){}});
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(sent, [[1, 'mi respuesta']]);
  for (const file of ['index.html', 'avatar.html']) {
    const html = fs.readFileSync(path.join(__dirname, '../dist', file), 'utf8');
    assert.match(html, /class="attention-panel comic-attention-panel"/);
    assert.match(html, /id="attention-close"[^>]*class="comic-button"/);
  }
  console.log('comic attention choices and custom answer passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
