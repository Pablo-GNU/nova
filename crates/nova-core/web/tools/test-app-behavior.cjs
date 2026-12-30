const { test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const root = path.join(__dirname, '..');
const modules = ['api', 'login', 'home', 'brain', 'router', 'balloon', 'polling', 'menu',
  'devices', 'activity', 'restart', 'providers', 'backups', 'backups-view'];
const source = modules.map(name => fs.readFileSync(path.join(root, `${name}.js`), 'utf8')
  .replace(/^import .*;\n/gm, '').replace(/^export /gm, '')).join('\n') + '\n' +
  fs.readFileSync(path.join(root, 'app.js'), 'utf8').replace(/^import .*;\n/gm, '');

function harness(hash, search = '') {
  const calls = [], timers = new Map(), events = {}, windowEvents = {}, statuses = {};
  const handlers = {};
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
    querySelectorAll: selector => selector === 'input' ?
      [nodes.user, nodes.password, ...nodes.page.querySelectorAll('input')] : [],
    addEventListener: (type, fn) => { events[type] = fn; }
  };
  const location = { hash, search };
  const data = {
    '/api/session': { user: 'demo', csrf: 'token', instance: 'old' },
    '/api/restart': { running: [] }, '/api/devices': { devices: [] },
    '/api/backups': { configured: true, running: true, items: [] },
    '/api/providers': { providers: [], login: { id: 'a', state: 'open',
      url: 'https://example.test/' } },
    '/api/brain': { versions: { nova: '1', brain: '1', extensions: '1' }, job: null }
  };
  const fetch = async (url, options) => {
    calls.push({ url, method: options?.method || 'GET', body: options?.body });
    if (handlers[url]) return handlers[url](options);
    const accepted = url === '/api/devices/pair' ||
      (url === '/api/restart' && options?.method === 'POST');
    return { status: statuses[url] ?? (accepted ? 202 : 200), json: async () => data[url] };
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
  return { calls, timers, document, nodes, data, statuses, handlers, events, location, windowEvents,
    flush, fire };
}

test('backups route loads once, stops on navigation and logout, and has a menu title', async () => {
  const html = fs.readFileSync(path.join(root, 'index.html'), 'utf8');
  assert.match(html, /<a href="#copias">Copias<\/a>[\s\S]*<a href="#reiniciar">/);
  for (const destination of ['#dispositivos', '#inicio']) {
    const h = harness('#copias');
    await h.flush();
    const count = () => h.calls.filter(call => call.url === '/api/backups').length;
    assert.equal(count(), 1);
    assert.equal(h.document.title, 'Nova · Copias');
    h.events.visibilitychange(); await h.flush();
    assert.equal(count(), 1);
    assert.ok([...h.timers.values()].some(timer => timer.delay === 2000));
    h.location.hash = destination; h.windowEvents.hashchange(); await h.flush();
    assert.ok(![...h.timers.values()].some(timer => timer.delay === 2000));
    assert.equal(count(), 1);
  }
  const h = harness('#copias'); await h.flush();
  assert.ok([...h.timers.values()].some(timer => timer.delay === 2000));
  h.nodes.logout.listeners.click(); await h.flush();
  assert.ok(![...h.timers.values()].some(timer => timer.delay === 2000));
  assert.equal(h.nodes.page.children.length, 0);
});

test('iPhone pairing panel is conditional and clears the code on close', async () => {
  const off = harness('#dispositivos');
  await off.flush();
  assert.ok(!off.nodes.page.querySelectorAll('button')
    .some(button => button.textContent === 'Vincular iPhone'));
  const h = harness('#dispositivos');
  h.data['/api/devices'] = { devices: [], pwa: { origin: 'https://nova.example:443',
    code_expires_in: null } };
  h.data['/api/devices/pwa/code'] = { code: 'ABCDE-FGHJK', expires_in: 600,
    origin: 'https://nova.example:443' };
  await h.flush();
  const button = h.nodes.page.querySelectorAll('button')
    .find(item => item.textContent === 'Vincular iPhone');
  assert.ok(button);
  button.listeners.click();
  await h.flush();
  const panel = h.nodes.page.children[0];
  const text = panel.children.map(child => child.textContent);
  assert.ok(text.includes('ABCDE-FGHJK'));
  assert.ok(text.includes('Abre Nova en el iPhone y escribe este código.'));
  assert.ok(text.includes('Un dispositivo nuevo no puede aprobar nada hasta que lo permitas con ' +
    'nova approvals allow.'));
  assert.ok(text.includes('https://nova.example:443'));
  assert.ok(text.includes('Cancelar código'));
  panel.children.find(child => child.textContent === 'Cerrar').listeners.click();
  assert.ok(!h.nodes.page.querySelectorAll('p').some(node => node.textContent === 'ABCDE-FGHJK'));
});

for (const ending of ['linked', 'expired', 'invalid']) {
  test(`iPhone panel shows only the ${ending} result after the code ends`, async () => {
    const h = harness('#dispositivos');
    const origin = 'https://nova.example:443';
    h.data['/api/devices'] = { devices: [], pwa: { origin, code_expires_in: null } };
    h.data['/api/devices/pwa/code'] = { code: 'ABCDE-FGHJK',
      expires_in: ending === 'expired' ? 0 : 600, origin };
    await h.flush();
    h.nodes.page.querySelectorAll('button')
      .find(button => button.textContent === 'Vincular iPhone').listeners.click();
    await h.flush();
    const tick = [...h.timers.values()].find(timer => timer.delay === 1000).fn;
    if (ending === 'expired') tick();
    else {
      h.data['/api/devices'] = { devices: ending === 'linked' ?
        [{ id: 'phone', name: 'iPhone', revoked: false }] : [],
        pwa: { origin, code_expires_in: null } };
      for (let i = 0; i < 10; i++) tick();
      await h.flush();
    }
    const text = h.nodes.page.children[0].children.map(child => child.textContent);
    const expected = ending === 'linked' ? ['Vincular iPhone', 'Dispositivo vinculado: iPhone.',
      'Un dispositivo nuevo no puede aprobar nada hasta que lo permitas con nova approvals allow.',
      'Cerrar'] : ['Vincular iPhone', ending === 'expired' ? 'El código ha caducado.' :
      'El código ya no es válido.', 'Crear otro', 'Cerrar'];
    assert.deepEqual(text, expected);
  });
}

test('titles follow navigation and return to sign-in on logout or expiry', async () => {
  const h = harness('#inicio');
  await h.flush();
  for (const [hash, title] of [['#inicio', 'Inicio'], ['#dispositivos', 'Dispositivos'],
    ['#cerebro', 'Cerebro'], ['#actividad', 'Actividad'], ['#reiniciar', 'Reiniciar']]) {
    h.location.hash = hash; h.windowEvents.hashchange(); await h.flush();
    assert.equal(h.document.title, `Nova · ${title}`);
  }
  h.nodes.logout.listeners.click(); await h.flush();
  assert.equal(h.document.title, 'Nova · Entrar');
  const expired = harness('#cerebro');
  expired.statuses['/api/brain'] = 401;
  await expired.flush();
  assert.equal(expired.document.title, 'Nova · Entrar');
});
test('activity reports started updates and refused pairing', async () => {
  const h = harness('#actividad');
  h.data['/api/activity'] = { more: false, items: [
    { at: 1, action: 'brain_update', result: 'ok' },
    { at: 1, action: 'brain_update', result: 'refused' },
    { at: 1, action: 'device_pair_start', result: 'refused' },
    { at: 1, action: 'login', result: 'ok' },
    { at: 1, action: 'provider_login', result: 'ok' },
    { at: 1, action: 'provider_login_end', result: 'ok' },
    { at: 1, action: 'provider_login_end', result: 'failed' }
  ] };
  await h.flush();
  const rows = h.nodes.page.children.filter(node => node.tagName === 'SECTION');
  assert.equal(rows[0].children[0].textContent, 'Actualización del cerebro');
  assert.match(rows[0].children[1].textContent, /· Empezada ·/);
  assert.match(rows[1].children[1].textContent, /· Rechazado ·/);
  assert.equal(rows[2].children[0].textContent, 'Vincular un equipo');
  assert.match(rows[2].children[1].textContent, /· Rechazado ·/);
  assert.match(rows[3].children[1].textContent, /· Hecho ·/);
  assert.equal(rows[4].children[0].textContent, 'Conexión con un proveedor');
  assert.match(rows[4].children[1].textContent, /· Empezada ·/);
  assert.equal(rows[5].children[0].textContent, 'Conexión con un proveedor');
  assert.match(rows[5].children[1].textContent, /· Conectado ·/);
  assert.match(rows[6].children[1].textContent, /· No conectado ·/);
});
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
test('default configuration shows provider controls', async () => {
  const h = harness('#cerebro');
  await h.flush();
  assert.ok(h.document.getElementById('provider-card'));
  assert.equal(h.calls.some(call => call.url === '/api/providers'), true);
});
test('disconnect immediately announces the provider was disconnected', async () => {
  const h = harness('#cerebro');
  const provider = { id: 'a', name: 'Proveedor A', connected: true };
  h.data['/api/providers'] = { providers: [provider], login: null };
  h.handlers['/api/providers/logout'] = async () => {
    provider.connected = false;
    return { status: 204, json: async () => null };
  };
  await h.flush();
  const card = () => h.document.getElementById('provider-card');
  card().querySelector('button').listeners.click();
  assert.equal(h.nodes['speech-title'].textContent, '¿Desconecto este proveedor?');
  card().querySelector('button').listeners.click();
  await h.flush();
  assert.ok(card().children.some(node => node.textContent === 'Proveedor A · No conectado'));
  assert.equal(h.nodes['speech-title'].textContent, 'Ya no uso ese proveedor.');
});
test('returning from a completed connection immediately restores the brain message', async () => {
  const h = harness('#cerebro');
  h.data['/api/brain'].job = { state: 'running' };
  h.data['/api/providers'] = { providers: [], login: { id: 'l', state: 'done' } };
  await h.flush();
  assert.equal(h.nodes['speech-title'].textContent, 'Ya estoy conectado.');
  h.document.getElementById('provider-card').querySelector('button').listeners.click();
  assert.equal(h.nodes['speech-title'].textContent, 'Estoy trabajando…');
  assert.equal(h.nodes['speech-detail'].textContent, 'Puedes seguir el progreso aquí.');
});
test('canceling either provider choice immediately restores the brain message', async () => {
  for (const connected of [true, false]) {
    const h = harness('#cerebro');
    h.data['/api/providers'] = { providers: [{ id: 'a', name: 'A', connected, oauth: true }],
      login: null };
    await h.flush();
    const card = () => h.document.getElementById('provider-card');
    card().querySelector('button').listeners.click();
    assert.equal(h.nodes['speech-title'].textContent,
      connected ? '¿Desconecto este proveedor?' : 'Vamos a conectar.');
    const cancel = card().querySelectorAll('button').find(button => button.textContent === 'Cancelar');
    cancel.listeners.click();
    assert.equal(h.nodes['speech-title'].textContent, 'Mi cerebro');
    assert.equal(h.nodes['speech-detail'].textContent, 'Aquí puedes cuidar de mi cerebro.');
  }
});
test('provider changes show a link to restart Nova', async () => {
  const h = harness('#cerebro');
  h.data['/api/providers'] = { providers: [], login: null, restart_required: true };
  await h.flush();
  const card = h.document.getElementById('provider-card');
  assert.ok(card.children.some(node =>
    node.textContent === 'Reinicia Nova para que use el cambio.'));
  assert.ok(card.querySelectorAll('a').some(link => link.href === '#reiniciar'));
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
test('confirmation screens focus their headings and repeated keys are ignored', async () => {
  const restart = harness('#reiniciar');
  await restart.flush();
  assert.equal(restart.document.activeElement.tagName, 'H2');
  const button = restart.nodes.page.querySelector('button');
  let prevented = false;
  restart.events.keydown({ key: 'Enter', repeat: true, target: button,
    preventDefault: () => { prevented = true; } });
  assert.equal(prevented, true);

  const devices = harness('#dispositivos');
  devices.data['/api/devices'].devices.push({ id: 'a', name: 'PC' });
  await devices.flush();
  devices.nodes.page.querySelectorAll('button')[1].listeners.click();
  assert.equal(devices.document.activeElement.tagName, 'H2');

  const provider = harness('#cerebro');
  provider.data['/api/providers'] = { providers: [{ id: 'a', name: 'A', connected: true }],
    login: null };
  await provider.flush();
  provider.document.getElementById('provider-card').querySelector('button').listeners.click();
  assert.equal(provider.document.activeElement.tagName, 'H2');
});
test('visibility does not discard local provider forms', async () => {
  const h = harness('#cerebro');
  h.data['/api/providers'] = { providers: [{ id: 'a', name: 'A', api_key: true }], login: null };
  await h.flush();
  h.document.getElementById('provider-card').querySelector('button').listeners.click();
  const input = h.document.getElementById('provider-card').querySelector('input');
  input.value = 'secret';
  h.document.hidden = true;
  h.events.visibilitychange();
  h.document.hidden = false;
  h.events.visibilitychange();
  await h.flush();
  assert.equal(h.document.getElementById('provider-card').querySelector('input'), input);
  assert.equal(input.value, 'secret');
});
test('failed pairing preserves the entered address', async () => {
  const h = harness('#dispositivos');
  h.statuses['/api/devices/pair'] = 422;
  h.data['/api/devices/pair'] = { error: 'invalid' };
  await h.flush();
  h.nodes.page.querySelector('button').listeners.click();
  const form = h.nodes.page.querySelector('form');
  form.querySelector('input').value = 'bad-address';
  form.listeners.submit({ preventDefault() {} });
  await h.flush();
  assert.equal(h.nodes.page.querySelector('input').value, 'bad-address');
});
test('provider key is sent and cleared, and sign-out clears page and inputs', async () => {
  const h = harness('#cerebro');
  h.data['/api/providers'] = { providers: [{ id: 'a', name: 'A', api_key: true }], login: null };
  await h.flush();
  h.document.getElementById('provider-card').querySelector('button').listeners.click();
  const form = h.nodes.page.querySelector('form');
  const input = form.querySelector('input');
  input.value = 'secret';
  form.listeners.submit({ preventDefault() {} });
  assert.equal(input.value, '');
  await h.flush();
  const post = h.calls.find(call => call.url === '/api/providers/login');
  assert.equal(JSON.parse(post.body).key, 'secret');
  h.nodes.user.value = 'person';
  h.nodes.password.value = 'password';
  const remaining = h.document.createElement('input');
  remaining.value = 'private';
  h.nodes.page.append(remaining);
  h.nodes.logout.listeners.click();
  await h.flush();
  assert.equal(h.nodes.page.children.length, 0);
  assert.equal(h.nodes.user.value, '');
  assert.equal(h.nodes.password.value, '');
  assert.equal(remaining.value, '');
});
test('each page returns to sign-in on 401', async () => {
  for (const [hash, url] of [['#inicio', '/api/home'], ['#cerebro', '/api/brain'],
    ['#cerebro', '/api/providers'], ['#dispositivos', '/api/devices'],
    ['#actividad', '/api/activity'], ['#reiniciar', '/api/restart'],
    ['#copias', '/api/backups']]) {
    const h = harness(hash);
    h.statuses[url] = 401;
    await h.flush();
    assert.equal(h.nodes.scene.hidden, true, hash);
    assert.equal(h.nodes.page.children.length, 0, hash);
  }
});
test('code remains until an in-flight poll completes and it is sent', async () => {
  const h = harness('#cerebro');
  await h.flush();
  let release;
  h.handlers['/api/providers'] = () => new Promise(resolve => { release = resolve; });
  const firing = h.fire(2000);
  await h.flush();
  const form = h.nodes.page.querySelector('form');
  const input = form.querySelector('input');
  input.value = 'code';
  form.listeners.submit({ preventDefault() {} });
  assert.equal(input.value, 'code');
  assert.equal(h.calls.filter(call => call.url === '/api/providers/answer').length, 0);
  delete h.handlers['/api/providers'];
  release({ status: 200, json: async () => h.data['/api/providers'] });
  await firing;
  await h.flush();
  assert.equal(input.value, '');
  const post = h.calls.find(call => call.url === '/api/providers/answer');
  assert.equal(JSON.parse(post.body).value, 'code');
});
test('focused provider stays mounted while brain content updates', async () => {
  const h = harness('#cerebro');
  await h.flush();
  const provider = h.document.getElementById('provider-card');
  const input = provider.querySelector('input');
  assert.ok(input);
  input.focus();
  const message = h.nodes['speech-title'].textContent;
  h.data['/api/brain'].versions.nova = '2';
  await h.fire(10000);
  assert.equal(h.document.getElementById('provider-card'), provider);
  assert.equal(h.document.activeElement, input);
  assert.equal(h.nodes['speech-title'].textContent, message);
  assert.match(h.nodes.page.children[0].children[1].textContent, /Nova 2/);
});
