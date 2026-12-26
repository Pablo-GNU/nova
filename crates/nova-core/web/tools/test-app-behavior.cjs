const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const root = path.join(__dirname, '..');
const modules = ['api', 'login', 'home', 'brain', 'router', 'balloon', 'polling', 'menu',
  'devices', 'activity', 'restart', 'providers'];
const source = modules.map(name => fs.readFileSync(path.join(root, `${name}.js`), 'utf8')
  .replace(/^export /gm, '')).join('\n') + '\n' +
  fs.readFileSync(path.join(root, 'app.js'), 'utf8').replace(/^import .*;\n/gm, '');

function harness(hash, search = '') {
  const calls = [], timers = new Map(), events = {}, windowEvents = {};
  let timerId = 0, document;
  class Node {
    constructor(tag = 'div') {
      this.tagName = tag.toUpperCase();
      this.children = [];
      this.classList = { toggle() {}, remove() {} };
      this.dataset = {};
      this.listeners = {};
      this.hidden = false;
      this.textContent = '';
    }
    append(...nodes) {
      for (const node of nodes) {
        if (typeof node !== 'object') continue;
        node.remove();
        node.parent = this;
        this.children.push(node);
      }
    }
    remove() {
      if (this.parent) this.parent.children = this.parent.children.filter(node => node !== this);
      this.parent = null;
    }
    replaceChildren(...nodes) {
      for (const child of this.children) child.parent = null;
      this.children = [];
      this.append(...nodes);
    }
    insertBefore(node, before) {
      node.remove();
      node.parent = this;
      this.children.splice(this.children.indexOf(before), 0, node);
    }
    contains(node) { return this === node || this.children.some(child => child.contains(node)); }
    addEventListener(type, fn) { this.listeners[type] = fn; }
    setAttribute() {}
    removeAttribute() {}
    focus() { document.activeElement = this; }
    querySelectorAll(selector) {
      const tags = selector.split(',').map(part => part.trim().split(':')[0].toUpperCase());
      const result = [];
      const visit = node => {
        for (const child of node.children) {
          if (tags.includes(child.tagName)) result.push(child);
          visit(child);
        }
      };
      visit(this);
      return result;
    }
    querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
  }
  const nodes = {};
  for (const id of ['password', 'loading', 'scene', 'login-view', 'unconfigured', 'heading',
    'subtitle', 'message', 'announcement', 'counter', 'submit', 'page', 'speech-title',
    'speech-detail', 'thought', 'menu', 'login-form', 'show-password', 'logout', 'balloon',
    'user']) nodes[id] = new Node();
  const frame = new Node(), speech = new Node();
  document = {
    hidden: false, activeElement: null, documentElement: new Node(),
    getElementById(id) {
      if (nodes[id]) return nodes[id];
      const visit = node => node.id === id ? node : node.children.map(visit).find(Boolean);
      return Object.values(nodes).map(visit).find(Boolean) || null;
    },
    createElement: tag => new Node(tag), createTextNode: () => new Node(),
    querySelector: selector => selector === '.frame' ? frame : speech,
    querySelectorAll: () => [], addEventListener: (type, fn) => { events[type] = fn; }
  };
  const location = { hash, search };
  const data = {
    '/api/session': { user: 'demo', csrf: 'token', instance: 'old' },
    '/api/restart': { running: [] }, '/api/devices': { devices: [] },
    '/api/providers': { providers: [], login: { id: 'a', state: 'open',
      url: 'https://example.test/' } },
    '/api/brain': { versions: { nova: '1', brain: '1', extensions: '1' }, job: null }
  };
  const fetch = async (url, options) => {
    calls.push({ url, method: options?.method || 'GET' });
    const accepted = url === '/api/devices/pair' ||
      (url === '/api/restart' && options?.method === 'POST');
    return { status: accepted ? 202 : 200, json: async () => data[url] };
  };
  const setTimeout = (fn, delay) => {
    const id = ++timerId;
    timers.set(id, { fn, delay });
    return id;
  };
  const clearTimeout = id => timers.delete(id);
  vm.runInNewContext(source, { document, location, fetch, setTimeout, clearTimeout,
    setInterval: setTimeout, clearInterval: clearTimeout, URL,
    window: { addEventListener: (type, fn) => { windowEvents[type] = fn; } },
    ResizeObserver: class { observe() {} } });
  const flush = async () => { for (let i = 0; i < 30; i++) await Promise.resolve(); };
  async function fire(delay) {
    const item = [...timers].find(([, value]) => value.delay === delay);
    assert.ok(item, `missing ${delay}ms timer`);
    timers.delete(item[0]);
    await item[1].fn();
    await flush();
  }
  return { calls, timers, document, nodes, data, events, location, windowEvents, flush, fire };
}

test('query parameters never cause a POST on startup', async () => {
  for (const hash of ['#reiniciar', '#dispositivos', '#cerebro']) {
    for (const search of ['?state=restarting&auto=1', '?state=slow', '?state=fingerprint',
      '?state=remove&theme=gentle', '?anything=else']) {
      const h = harness(hash, search);
      await h.flush();
      assert.deepEqual(h.calls.filter(call => call.method === 'POST'), [], `${hash}${search}`);
    }
  }
});
test('provider polling re-arms while hidden and refreshes on visibility', async () => {
  const h = harness('#cerebro');
  await h.flush();
  const count = () => h.calls.filter(call => call.url === '/api/providers').length;
  assert.equal(count(), 1);
  h.document.hidden = true;
  h.events.visibilitychange();
  await h.fire(2000);
  await h.fire(2000);
  assert.equal(count(), 1);
  h.document.hidden = false;
  h.events.visibilitychange();
  await h.flush();
  assert.equal(count(), 2);
});
test('restart timeout offers a check without another restart request', async () => {
  const h = harness('#reiniciar');
  await h.flush();
  h.nodes.page.querySelector('button').listeners.click();
  await h.flush();
  await h.fire(120000);
  const button = h.nodes.page.querySelector('button');
  assert.equal(button.textContent, 'Comprobar otra vez');
  button.listeners.click();
  await h.flush();
  assert.equal(h.calls.filter(call => call.method === 'POST').length, 1);
  assert.ok([...h.timers.values()].some(timer => timer.delay === 2000));
});
test('fingerprint confirmation focuses its heading, not its approval button', async () => {
  const h = harness('#dispositivos');
  h.data['/api/devices/pair'] = { request: 'r', name: 'Equipo', fingerprint: '1234' };
  await h.flush();
  h.nodes.page.querySelector('button').listeners.click();
  const form = h.nodes.page.querySelector('form');
  form.querySelector('input').value = '192.0.2.50:7000';
  form.listeners.submit({ preventDefault() {} });
  await h.flush();
  assert.equal(h.document.activeElement.tagName, 'H2');
  assert.equal(h.document.activeElement.textContent, 'Equipo');
});
test('focused provider stays mounted while brain content updates', async () => {
  const h = harness('#cerebro');
  await h.flush();
  const provider = h.document.getElementById('provider-card');
  const input = provider.querySelector('input');
  assert.ok(input);
  input.focus();
  h.data['/api/brain'].versions.nova = '2';
  await h.fire(10000);
  assert.equal(h.document.getElementById('provider-card'), provider);
  assert.equal(h.document.activeElement, input);
  assert.match(h.nodes.page.children[0].children[1].textContent, /Nova 2/);
});
