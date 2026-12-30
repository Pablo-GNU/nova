const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const root = path.join(__dirname, '..');
const csp = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; " +
  "connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";
let failures = 0;
let until = 0;
let signedIn = false;
let job = null;
let providerLogin = null;
let backupConfigured = process.env.COPIAS === 'llena';
let backupRunning = false;
let backupItems = backupConfigured ? [1, 2, 3].map((n) => ({
  file: `copia-${n}.nova`, at: Math.floor(Date.now() / 1000) - n * 86400,
  bytes: n * 1024 * 1024, automatic: true, warnings: []
})) : [];
let backupFailure = backupConfigured ? { at: Math.floor(Date.now() / 1000),
  message: 'No se pudo completar la copia.' } : null;
const providers = [
  { id: 'a', name: 'Proveedor A', oauth: true, api_key: false, connected: false },
  { id: 'b', name: 'Proveedor B', oauth: false, api_key: true, connected: false },
  { id: 'c', name: 'Proveedor C', oauth: true, api_key: false, connected: false }
];
let restartingUntil = 0;
let instance = randomUUID();
const actions = ['login', 'brain_update', 'extensions', 'upgrade', 'device_paired',
  'device_removed', 'provider_connected', 'provider_disconnected', 'restart', 'logout',
  'login', 'device_pair_start'];
const activity = actions.map((action, index) => ({ id: String(12 - index), action,
  at: Math.floor(Date.now() / 1000) - Math.floor(index / 4) * 86400 - index * 600,
  result: index === 3 ? 'failed' : [6, 11].includes(index) ? 'refused' : 'ok',
  address: `192.0.2.${10 + index}` }));
let paired = null;
let nextId = 5;
let devices = [
  { id: '1', name: 'PC del salón', kind: 'node', parent: null, online: true,
    last_seen: Math.floor(Date.now() / 1000) - 300, approver: true, revoked: false },
  { id: '2', name: 'Móvil', kind: 'control', parent: null, online: true,
    last_seen: Math.floor(Date.now() / 1000) - 60, approver: true, revoked: false },
  { id: '3', name: 'Placa de la cocina', kind: 'terminal', parent: '1', online: true,
    last_seen: Math.floor(Date.now() / 1000), approver: false, revoked: false },
  { id: '4', name: 'Tablet', kind: 'control', parent: null, online: false,
    last_seen: Math.floor(Date.now() / 1000) - 86400, approver: false, revoked: false }
];
const token = 'preview-csrf';
const files = new Map([
  ['/', ['index.html', 'text/html; charset=utf-8']],
  ...['app.css', 'app.js', 'api.js', 'login.js', 'home.js', 'brain.js', 'router.js',
    'balloon.js', 'polling.js', 'menu.js', 'devices.js', 'activity.js', 'restart.js',
    'providers.js', 'backups.js', 'backups-view.js',
    'avatar-pablo.webp', 'avatar-gentle.webp'].map(name => [`/${name}`, [name,
    name.endsWith('.css') ? 'text/css; charset=utf-8' : name.endsWith('.js') ?
      'text/javascript; charset=utf-8' : 'image/webp']])
]);
http.createServer((req, res) => {
  res.setHeader('Content-Security-Policy', csp);
  res.setHeader('X-Content-Type-Options', 'nosniff');
  res.setHeader('Cache-Control', 'no-store');
  res.setHeader('Referrer-Policy', 'same-origin');
  const url = new URL(req.url, 'http://127.0.0.1:8932');
  const referer = req.headers.referer ? new URL(req.headers.referer) : url;
  const forced = referer.searchParams.get('state');
  const auto = referer.searchParams.get('auto') === '1';
  const authorized = auto || (signedIn && (req.headers.cookie || '').split(/;\s*/)
    .includes('preview-session=demo'));
  const theme = referer.searchParams.get('theme') === 'gentle' ? 'gentle' : 'pablo';
  const json = (status, data) => {
    res.writeHead(status, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(data));
  };
  if (url.pathname === '/api/providers' && req.method === 'GET') {
    if (!authorized) return json(401, {});
    const state = { 'provider-open': 'open', 'provider-code': 'code',
      'provider-device': 'device', 'provider-failed': 'failed', 'provider-done': 'done' }[forced];
    const login = state ? { id: 'muestra', provider: state === 'device' ? 'c' : 'a', state,
      url: 'https://example.test/entrar', user_code: 'ABCD-1234' } :
      forced === 'provider-list' ? null : providerLogin;
    return json(200, { providers, login });
  }
  if (url.pathname.startsWith('/api/providers/') && req.method === 'POST') {
    if (!authorized) return json(401, {});
    if (req.headers['x-nova-csrf'] !== token) return json(403, {});
    let body = '';
    req.on('data', chunk => { body += chunk; });
    req.on('end', () => {
      let input; try { input = JSON.parse(body); } catch { return json(400, {}); }
      if (url.pathname === '/api/providers/login') {
        const provider = providers.find(item => item.id === input.provider);
        if (!provider || !provider[input.method]) return json(400, {});
        if (providerLogin && !['done', 'failed'].includes(providerLogin.state)) return json(409, {});
        if (input.method === 'api_key') {
          if (!input.key || input.key.startsWith('!')) return json(422, {});
          provider.connected = true;
          providerLogin = { id: 'muestra', provider: provider.id, state: 'done' };
        } else {
          providerLogin = { id: 'muestra', provider: provider.id,
            state: provider.id === 'c' ? 'device' : 'open',
            url: 'https://example.test/entrar', user_code: 'ABCD-1234' };
          if (provider.id === 'c') {
            const current = providerLogin;
            setTimeout(() => {
              if (providerLogin === current) { provider.connected = true; current.state = 'done'; }
            }, 10000);
          }
        }
        return json(202, {});
      }
      if (url.pathname === '/api/providers/logout') {
        const provider = providers.find(item => item.id === input.provider);
        if (!provider) return json(404, {});
        provider.connected = false; providerLogin = null; return json(200, {});
      }
      if (!providerLogin || providerLogin.id !== input.id) return json(404, {});
      if (url.pathname === '/api/providers/cancel') { providerLogin = null; return json(200, {}); }
      if (url.pathname === '/api/providers/answer') {
        const current = providerLogin;
        current.state = 'working';
        setTimeout(() => {
          if (providerLogin === current) {
            const provider = providers.find(item => item.id === current.provider);
            provider.connected = true; current.state = 'done';
          }
        }, 1500);
        return json(202, {});
      }
      return json(404, {});
    });
    return;
  }
  if (url.pathname === '/api/backups' && req.method === 'GET') {
    if (!authorized) return json(401, {});
    return json(200, { configured: backupConfigured, running: backupRunning,
      items: backupItems, lastOk: backupItems[0] || null, lastFailure: backupFailure });
  }
  if (url.pathname === '/api/backups/download' && req.method === 'GET') {
    if (!authorized) return json(401, {});
    if (!backupItems.some(item => item.file === url.searchParams.get('file'))) {
      return json(404, { error: 'not_found' });
    }
    res.writeHead(200, { 'Content-Type': 'application/octet-stream' });
    return res.end(Buffer.from('copia de muestra'));
  }
  if (url.pathname.startsWith('/api/backups/') && req.method === 'POST') {
    if (!authorized) return json(401, {});
    if (req.headers['x-nova-csrf'] !== token) return json(403, {});
    let body = '';
    req.on('data', chunk => { body += chunk; });
    req.on('end', () => {
      let input; try { input = JSON.parse(body); } catch { return json(400, {}); }
      if (url.pathname === '/api/backups/passphrase') {
        if (!backupConfigured && input.account !== 'demo-demo-demo') return json(403, { error: 'wrong_account' });
        if (backupConfigured && input.current === 'incorrecta-123') {
          return json(403, { error: 'wrong_passphrase' });
        }
        if (typeof input.new !== 'string' || [...input.new].length < 12 ||
            [...input.new].length > 256 || (backupConfigured && !input.current)) {
          return json(422, { error: 'invalid' });
        }
        backupConfigured = true; return json(200, {});
      }
      if (!backupConfigured) return json(409, { error: 'not_configured' });
      if (url.pathname === '/api/backups/run') {
        if (backupRunning) return json(409, { error: 'busy' });
        backupRunning = true;
        setTimeout(() => {
          backupRunning = false;
          backupItems.unshift({ file: `copia-${randomUUID()}.nova`,
            at: Math.floor(Date.now() / 1000), bytes: 2048, automatic: false, warnings: [] });
          backupFailure = null;
        }, 3000);
        return json(202, {});
      }
      if (url.pathname === '/api/backups/delete') {
        if (!backupItems.some(item => item.file === input.file)) return json(404, { error: 'not_found' });
        if (backupItems.length === 1) return json(409, { error: 'last_copy' });
        backupItems = backupItems.filter(item => item.file !== input.file);
        return json(200, {});
      }
      return json(404, {});
    });
    return;
  }
  if (url.pathname === '/api/activity' && req.method === 'GET') {
    if (!authorized) return json(401, {});
    const before = url.searchParams.get('before');
    const start = before === null ? 0 : activity.findIndex(item => item.id === before) + 1;
    const items = activity.slice(start, start + 5);
    return json(200, { items, more: start + items.length < activity.length });
  }
  if (url.pathname === '/api/restart') {
    if (!authorized) return json(401, {});
    if (req.method === 'GET') return json(200, { running: [
      { kind: 'agent', name: 'Una tarea del cerebro' },
      { kind: 'transfer', name: 'Una transferencia' }
    ] });
    if (req.method === 'POST') {
      if (req.headers['x-nova-csrf'] !== token) return json(403, {});
      let body = '';
      req.on('data', chunk => { body += chunk; });
      req.on('end', () => {
        let input;
        try { input = JSON.parse(body); } catch { return json(400, {}); }
        if (input?.confirm !== true) return json(422, {});
        restartingUntil = Date.now() + 6000;
        return json(202, {});
      });
      return;
    }
  }
  if (url.pathname === '/api/devices' && req.method === 'GET') {
    if (!authorized) return json(401, {});
    return json(200, { devices });
  }
  if (url.pathname.startsWith('/api/devices/') && req.method === 'POST') {
    if (!authorized) return json(401, {});
    if (req.headers['x-nova-csrf'] !== token) return json(403, {});
    let body = '';
    req.on('data', chunk => { body += chunk; });
    req.on('end', () => {
      let input; try { input = JSON.parse(body); } catch { return json(400, {}); }
      if (url.pathname === '/api/devices/remove') {
        if (!devices.some(device => device.id === input.id)) return json(404, {});
        if (devices.some(device => device.parent === input.id)) {
          return json(409, { error: 'children' });
        }
        devices = devices.filter(device => device.id !== input.id);
        res.writeHead(204); return res.end();
      }
      if (url.pathname === '/api/devices/pair') {
        if (input.address !== '192.0.2.50:7000') return json(422, { error: 'unreachable' });
        paired = { request: 'solicitud', fingerprint: '123456789ABCDEF0',
          name: 'Equipo nuevo', kind: 'node' };
        return json(202, paired);
      }
      if (!paired || input.request !== paired.request) return json(409, { error: 'expired' });
      if (url.pathname === '/api/devices/pair/confirm') {
        const id = String(nextId++);
        devices.push({ id, name: paired.name, kind: paired.kind, parent: null, online: true,
          last_seen: Math.floor(Date.now() / 1000), approver: false, revoked: false });
        paired = null; return json(200, { id });
      }
      if (url.pathname === '/api/devices/pair/cancel') {
        paired = null; res.writeHead(204); return res.end();
      }
      return json(404, {});
    });
    return;
  }
  if (url.pathname === '/api/session') {
    if (restartingUntil && (forced === 'slow' || Date.now() < restartingUntil)) {
      return req.socket.destroy();
    }
    if (restartingUntil) {
      restartingUntil = 0;
      instance = randomUUID();
      signedIn = false;
      return json(401, {});
    }
    if (forced === 'unconfigured') return json(503, { error: 'not_configured' });
    if (forced === 'offline') return json(500, {});
    if (['rejected', 'wait'].includes(forced)) return json(401, {});
    return authorized ? json(200, { user: 'demo', csrf: token, instance }) : json(401, {});
  }
  if (url.pathname === '/api/home') {
    if (!authorized) return json(401, {});
    return json(200, { version: '1.8.2', started_at: Math.floor(Date.now() / 1000) - 3600,
      brain: { state: forced === 'down' ? 'down' : forced === 'starting' ? 'starting' : 'ready',
        version: '1.0', provider: forced !== 'noprovider' },
      devices: { online: 2, total: 3, list: [{ name: 'Móvil', online: true },
        { name: 'PC', online: true }, { name: 'Tablet', online: false }] },
      pending: forced === 'pending' ? 1 : 0, theme });
  }
  if (url.pathname === '/api/brain') {
    if (!authorized) return json(401, {});
    const state = ['running', 'done', 'failed', 'refused'].includes(forced) ? forced : null;
    return json(200, { versions: { nova: '1.8.2', brain: '1.0', extensions: '1.0' },
      state: 'ready', provider: forced === 'noprovider' ? null :
        { id: 'preview', name: 'Proveedor', connected: true },
      job: state ? { id: 'preview', kind: 'update', state, lines: ['Preparando actualización…'] } : job });
  }
  if (url.pathname === '/api/brain/job' && req.method === 'POST') {
    if (!authorized) return json(401, {});
    if (req.headers['x-nova-csrf'] !== token) return json(403, {});
    let body = '';
    req.on('data', chunk => { body += chunk; });
    req.on('end', () => {
      let input; try { input = JSON.parse(body); } catch { return json(400, {}); }
      if (!['update', 'extensions', 'upgrade'].includes(input.kind)) return json(400, {});
      if (job?.state === 'running') return json(409, { error: 'busy' });
      job = { id: 'preview', kind: input.kind, state: 'running', lines: ['Preparando…'] };
      setTimeout(() => { job.state = 'done'; job.lines.push('Terminado.'); }, 5000);
      return json(202, { id: job.id });
    });
    return;
  }
  if (url.pathname === '/api/login' && req.method === 'POST') {
    let body = '';
    req.on('data', chunk => { body += chunk; });
    req.on('end', () => {
      let input; try { input = JSON.parse(body); } catch { return json(400, {}); }
      if (forced === 'offline') return json(500, {});
      if (forced === 'unconfigured') return json(503, {});
      if (forced === 'wait' || Date.now() < until) return json(429, { seconds: 8 });
      if (forced !== 'rejected' && input.user === 'demo' && input.password === 'demo-demo-demo') {
        failures = 0; signedIn = true;
        res.setHeader('Set-Cookie', 'preview-session=demo; HttpOnly; SameSite=Strict; Path=/');
        return json(200, { user: 'demo', csrf: token });
      }
      if (++failures >= 3) { failures = 0; until = Date.now() + 8000; return json(429, { seconds: 8 }); }
      return json(401, { error: 'rejected' });
    });
    return;
  }
  if (url.pathname === '/api/logout' && req.method === 'POST') {
    if (req.headers['x-nova-csrf'] !== token) return json(403, {});
    signedIn = false; return json(200, {});
  }
  if (url.pathname === '/preview-script.js') {
    res.writeHead(200, { 'Content-Type': 'text/javascript; charset=utf-8' });
    return res.end(`
      const state = new URLSearchParams(location.search).get('state');
      const click = text => {
        const button = [...document.querySelectorAll('button')]
          .find(item => item.textContent.trim() === text);
        if (!button) return false;
        button.click();
        return true;
      };
      let step = 0;
      const timer = setInterval(() => {
        if (['restarting', 'slow'].includes(state) && click('Reiniciar ahora')) {
          clearInterval(timer);
        } else if (state === 'remove' && document.querySelector('.device-remove')) {
          document.querySelector('.device-remove').click();
          clearInterval(timer);
        } else if (['pair', 'fingerprint'].includes(state)) {
          if (!step && [...document.querySelectorAll('button')]
            .some(button => button.textContent.trim() === 'Vincular un equipo')) {
            click('Vincular un equipo');
            step++;
          }
          const input = document.querySelector('input[placeholder="192.0.2.50:7000"]');
          if (step && input) {
            if (state === 'fingerprint') {
              input.value = '192.0.2.50:7000';
              input.form.requestSubmit();
            }
            clearInterval(timer);
          }
        } else if (['rejected', 'wait'].includes(state)) {
          const form = document.querySelector('#login-form');
          if (form && !form.closest('.frame').hidden) {
            document.querySelector('#user').value = 'preview';
            document.querySelector('#password').value = 'preview';
            form.requestSubmit();
            clearInterval(timer);
          }
        } else if (!['restarting', 'slow'].includes(state)) clearInterval(timer);
      }, 100);
      setTimeout(() => clearInterval(timer), 10000);
    `);
  }
  const file = files.get(url.pathname);
  if (!file) return json(404, {});
  fs.readFile(path.join(root, file[0]), (error, data) => {
    if (error) return json(404, {});
    res.writeHead(200, { 'Content-Type': file[1] });
    if (url.pathname === '/') {
      let html = data.toString().replace('</body>', '<script src="/preview-script.js"></script></body>');
      if (url.searchParams.get('theme') === 'gentle') {
        html = html.replace('data-theme="pablo"', 'data-theme="gentle"');
      }
      return res.end(html);
    }
    res.end(data);
  });
}).listen(8932, '127.0.0.1');
