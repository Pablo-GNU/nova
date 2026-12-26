const http = require('node:http');
const fs = require('node:fs');
const path = require('node:path');
const root = path.join(__dirname, '..');
const csp = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; " +
  "connect-src 'self'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'";
let failures = 0;
let until = 0;
let signedIn = false;
let job = null;
const token = 'preview-csrf';
const files = new Map([
  ['/', ['index.html', 'text/html; charset=utf-8']],
  ...['app.css', 'app.js', 'api.js', 'login.js', 'home.js', 'brain.js', 'router.js',
    'balloon.js', 'polling.js', 'menu.js',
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
  const theme = referer.searchParams.get('theme') === 'gentle' ? 'gentle' : 'pablo';
  const json = (status, data) => {
    res.writeHead(status, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(data));
  };
  if (url.pathname === '/api/session') {
    if (forced === 'unconfigured') return json(503, { error: 'not_configured' });
    if (forced === 'offline') return json(500, {});
    if (['rejected', 'wait'].includes(forced)) return json(401, {});
    return signedIn || auto ? json(200, { user: 'demo', csrf: token }) : json(401, {});
  }
  if (url.pathname === '/api/home') {
    if (!signedIn && !auto) return json(401, {});
    return json(200, { version: '1.8.2', started_at: Math.floor(Date.now() / 1000) - 3600,
      brain: { state: forced === 'down' ? 'down' : forced === 'starting' ? 'starting' : 'ready',
        version: '1.0', provider: forced !== 'noprovider' },
      devices: { online: 2, total: 3, list: [{ name: 'Móvil', online: true },
        { name: 'PC', online: true }, { name: 'Tablet', online: false }] },
      pending: forced === 'pending' ? 1 : 0, theme });
  }
  if (url.pathname === '/api/brain') {
    if (!signedIn && !auto) return json(401, {});
    const state = ['running', 'done', 'failed', 'refused'].includes(forced) ? forced : null;
    return json(200, { versions: { nova: '1.8.2', brain: '1.0', extensions: '1.0' },
      state: 'ready', provider: forced === 'noprovider' ? null :
        { id: 'preview', name: 'Proveedor', connected: true },
      job: state ? { id: 'preview', kind: 'update', state, lines: ['Preparando actualización…'] } : job });
  }
  if (url.pathname === '/api/brain/job' && req.method === 'POST') {
    if (!signedIn && !auto) return json(401, {});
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
        failures = 0; signedIn = true; return json(200, { user: 'demo', csrf: token });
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
  const file = files.get(url.pathname);
  if (!file) return json(404, {});
  fs.readFile(path.join(root, file[0]), (error, data) => {
    if (error) return json(404, {});
    res.writeHead(200, { 'Content-Type': file[1] });
    if (url.pathname === '/app.js' && ['rejected', 'wait'].includes(forced)) {
      return res.end(data.toString().replace(/controller\.start\(\);\s*$/,
        'controller.start().then(() => controller.submit("preview", "preview"));'));
    }
    if (url.pathname === '/' && url.searchParams.get('theme') === 'gentle') {
      return res.end(data.toString().replace('data-theme="pablo"', 'data-theme="gentle"'));
    }
    res.end(data);
  });
}).listen(8932, '127.0.0.1');
