const assert = require('node:assert/strict');
const {create, mount} = require('../dist/attention.js');
(async () => {
  const question = {id: 1, kind: 'needs_you', node: 'n', session: 's', detail: 'Question?', options: ['yes', 'no']};
  const finished = {id: 2, kind: 'finished', node: 'n', session: 's2', detail: 'Completed report'};
  const notice = {id: 3, kind: 'notice', node: 'n', session: 's3', detail: 'TPS'};
  const failed = {id: 4, kind: 'failed', node: 'n', session: 's4', detail: 'Fallo informado'};
  const calls = [];
  const transport = {list: async () => ({items: [question, finished, notice, failed]}), answer: async (...args) => calls.push(['answer', ...args]), dismiss: async id => calls.push(['dismiss', id])};
  const view = create(transport);
  await view.refresh();
  assert.deepEqual(view.state().items.map(i => i.id), [1, 2, 4]);
  view.changed({item: notice});
  assert.equal(view.state().count, 3);
  class Element {
    constructor(tag) { this.tag = tag; this.children = []; this.handlers = {}; this.hidden = true; }
    addEventListener(type, cb) { this.handlers[type] = cb; }
    setAttribute() {}
    append(...children) { this.children.push(...children); }
    replaceChildren(...children) { this.children = children; }
  }
  const ids = ['attention-badge', 'attention-dialog', 'attention-close', 'attention-items', 'attention-status'];
  const elements = Object.fromEntries(ids.map(id => [id, new Element(id)]));
  const doc = {getElementById: id => elements[id], createElement: tag => new Element(tag), addEventListener() {}};
  await mount(doc, transport, async () => {});
  const row = elements['attention-items'].children[1];
  assert.equal(row.children[1].textContent, 'Completed report');
  assert.equal(row.children.length, 3);
  assert.equal(row.children[2].tag, 'button');
  assert.match(row.children[2].textContent, /visto|descartar/i);
  const failedRow = elements['attention-items'].children[2];
  assert.equal(failedRow.children[1].textContent, 'Fallo informado');
  assert.equal(failedRow.children.length, 3);
  assert.equal(failedRow.children[2].tag, 'button');
  failedRow.children[2].handlers.click();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(calls, [['dismiss', 4]]);
  row.children[2].handlers.click();
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(calls, [['dismiss', 4], ['dismiss', 2]]);
  assert.equal(elements['attention-items'].children.length, 1);
  console.log('finished notifications are informational and dismissable');
})().catch(error => { console.error(error); process.exitCode = 1; });
