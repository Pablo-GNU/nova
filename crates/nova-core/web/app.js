import { createApi } from './api.js';
import { createLogin } from './login.js';
import { homeMessage, startedAt } from './home.js';
import { brainMessage, jobLines, shouldPoll, jobConflict } from './brain.js';
import { routeFor } from './router.js';
import { balloonPath } from './balloon.js';
import { createPoller } from './polling.js';
import { closeMenuOnEscape } from './menu.js';

const byId = id => document.getElementById(id);
const api = createApi();
const password = byId('password');
let signedIn = false;
let lastState = '';
let menuTrigger;
let loadingTimer = setTimeout(() => { byId('loading').hidden = false; }, 400);
const controller = createLogin({
  api,
  clearPassword: () => { password.value = ''; },
  focusPassword: () => password.focus(),
  render: ({ state, message }) => {
    const wasSignedIn = signedIn;
    clearTimeout(loadingTimer);
    byId('loading').hidden = true;
    signedIn = state === 'signed-in';
    document.querySelector('.frame').hidden = signedIn;
    byId('scene').hidden = !signedIn;
    byId('login-view').hidden = state === 'unconfigured';
    byId('unconfigured').hidden = state !== 'unconfigured';
    byId('heading').textContent = state === 'unconfigured' ? 'Prepara el acceso' : '¡Hola de nuevo!';
    byId('subtitle').textContent = state === 'unconfigured' ?
      'Un paso en el servidor antes de empezar.' : 'Entra para cuidar de Nova desde casa.';
    byId('message').hidden = !message;
    if (state === 'wait') {
      if (lastState !== 'wait') byId('announcement').textContent = message;
      byId('announcement').className = 'sr-only';
      byId('counter').textContent = message || '';
    } else {
      byId('announcement').className = '';
      byId('announcement').textContent = message || '';
      byId('counter').textContent = '';
    }
    byId('submit').disabled = state === 'sending' || state === 'wait';
    byId('submit').textContent = state === 'sending' ? 'Entrando…' : 'Entrar →';
    lastState = state;
    if (signedIn && !wasSignedIn) navigate();
    if (!signedIn && wasSignedIn) poller.pause();
  }
});
function element(tag, text, className) {
  const node = document.createElement(tag);
  if (text) node.textContent = text;
  if (className) node.className = className;
  return node;
}
function speech(message) {
  byId('speech-title').textContent = message.title;
  byId('speech-detail').textContent = message.detail;
  byId('thought').hidden = !message.thinking;
}
function card(title, detail, href) {
  const node = element(href ? 'a' : 'section', '', 'scene-card');
  if (href) node.href = `#${href}`;
  node.append(element('h2', title), element('p', detail));
  return node;
}
function renderHome(data) {
  const page = byId('page');
  page.replaceChildren();
  page.classList.toggle('offline', !data);
  speech(homeMessage(data));
  if (!data) {
    for (const name of ['Nova', 'Cerebro', 'Dispositivos']) page.append(card(name, 'Sin conexión'));
    return;
  }
  document.documentElement.dataset.theme = data.theme === 'gentle' ? 'gentle' : 'pablo';
  page.append(card('Nova', `Versión ${data.version} · En marcha desde ${startedAt(data.started_at)}`, 'inicio'));
  const state = { ready: 'Listo', starting: 'Arrancando', down: 'Sin conexión' }[data.brain.state];
  page.append(card('Cerebro', `${state} · ${data.brain.provider ? 'Proveedor conectado' :
    'Proveedor no conectado'}`, 'cerebro'));
  const devices = card('Dispositivos', `${data.devices.online} de ${data.devices.total} conectados`,
    'dispositivos');
  const list = element('p');
  for (const device of data.devices.list) {
    const item = element('span', '', 'device');
    const dot = element('span', '● ', device.online ? 'online' : 'disconnected');
    dot.setAttribute('aria-hidden', 'true');
    item.append(dot, document.createTextNode(device.name),
      element('span', device.online ? ' conectado ' : ' desconectado ', 'sr-only'));
    list.append(item, document.createTextNode(' '));
  }
  devices.append(list); page.append(devices);
}
function renderBrain(data) {
  const page = byId('page');
  page.replaceChildren(); page.classList.remove('offline');
  speech(brainMessage(data.job));
  const versions = card('Cerebro', `Nova ${data.versions.nova} · Cerebro ${data.versions.brain} · ` +
    `Extensiones ${data.versions.extensions}`);
  page.append(versions);
  const provider = card('Proveedor', data.provider?.connected ?
    `${data.provider.name} conectado` : 'Sin proveedor conectado');
  const connect = element('button', 'Conectar · Próximamente'); connect.disabled = true;
  provider.append(connect); page.append(provider);
  const job = data.job;
  if (job) {
    const output = card('Actualización', { running: 'En curso', done: 'Terminada',
      failed: 'Fallida', refused: 'No disponible' }[job.state]);
    const pre = element('pre', jobLines(job), 'job-output'); pre.setAttribute('aria-live', 'polite');
    if (shouldPoll(job)) output.append(element('div', '', 'progress-stripe'));
    output.append(pre); page.append(output);
  }
  if (!shouldPoll(job)) {
    const actions = card('Mantener Nova al día', 'Elige una acción.');
    for (const [kind, label, description] of [
      ['update', 'Actualizar Nova', 'Pone al día el motor del cerebro.'],
      ['extensions', 'Actualizar extensiones', 'Pone al día los complementos.']
    ]) {
      const button = element('button', label);
      button.addEventListener('click', () => startJob(kind));
      actions.append(element('p', description), button);
    }
    const more = element('details');
    more.append(element('summary', 'Más opciones'),
      element('p', 'Instala la próxima versión completa del cerebro. Tarda más.'));
    const upgrade = element('button', 'Cambiar a una versión nueva');
    upgrade.addEventListener('click', () => startJob('upgrade'));
    more.append(upgrade); actions.append(more); page.append(actions);
  }
}
async function startJob(kind) {
  try {
    const result = await api.job(kind, controller.getCsrf());
    if (result.status === 401) return controller.expire();
    if (result.status === 409) {
      speech(jobConflict(result.data?.error));
      return;
    }
    await poller.refresh();
  } catch { speech(homeMessage(null)); }
}
const poller = createPoller({
  request: current => current === 'inicio' ? api.home() : api.brain(),
  route: () => routeFor(location.hash),
  hidden: () => document.hidden || !signedIn,
  render: (current, data) => current === 'inicio' ? renderHome(data) : renderBrain(data),
  offline: () => renderHome(null),
  expire: () => controller.expire()
});
function refresh() {
  const current = routeFor(location.hash);
  byId('scene').classList.toggle('brain-page', current === 'cerebro');
  if (current !== 'inicio' && current !== 'cerebro') {
    poller.pause();
    speech({ title: 'Próximamente', detail: 'Esta página todavía no está disponible.' });
    byId('page').replaceChildren(card('Próximamente', 'Estamos preparando esta página.'));
    return;
  }
  return poller.refresh();
}
function navigate() {
  if (!signedIn) return;
  const route = routeFor(location.hash);
  document.querySelectorAll('.scene nav a').forEach(link => {
    if (link.hash === `#${route}`) link.setAttribute('aria-current', 'page');
    else link.removeAttribute('aria-current');
  });
  refresh();
}
byId('login-form').addEventListener('submit', event => {
  event.preventDefault(); controller.submit(byId('user').value, password.value);
});
byId('show-password').addEventListener('click', event => {
  const showing = password.type === 'password';
  password.type = showing ? 'text' : 'password';
  event.currentTarget.setAttribute('aria-pressed', String(showing));
  event.currentTarget.textContent = showing ? 'Ocultar' : 'Ver';
});
document.querySelectorAll('.menu-toggle').forEach(button => button.addEventListener('click', () => {
  menuTrigger = button;
  byId('menu').hidden = !byId('menu').hidden;
  document.querySelectorAll('.menu-toggle').forEach(item =>
    item.setAttribute('aria-expanded', String(!byId('menu').hidden)));
}));
document.addEventListener('keydown', event => closeMenuOnEscape(event, byId('menu'), menuTrigger,
  document.querySelectorAll('.menu-toggle')));
byId('logout').addEventListener('click', () => { byId('menu').hidden = true; controller.logout(); });
window.addEventListener('hashchange', navigate);
document.addEventListener('visibilitychange', () => { if (!document.hidden) refresh(); else poller.pause(); });
const balloon = byId('balloon');
const speechBox = document.querySelector('.speech');
new ResizeObserver(() => {
  const width = speechBox.offsetWidth;
  const height = speechBox.offsetHeight;
  balloon.setAttribute('viewBox', `0 0 ${width} ${height + 40}`);
  balloon.querySelector('path').setAttribute('d', balloonPath(width, height, true));
}).observe(speechBox);
controller.start();
