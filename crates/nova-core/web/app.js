import { createApi } from './api.js';
import { createLogin } from './login.js';
import { homeMessage, providerStatus, startedAt } from './home.js';
import { brainMessage, jobLines, shouldPoll, jobConflict } from './brain.js';
import { routeFor } from './router.js';
import { balloonPath } from './balloon.js';
import { createPoller } from './polling.js';
import { closeMenuOnEscape } from './menu.js';
import { createDevices, deviceKind, fingerprintGroups, lastSeen } from './devices.js';
import { createActivity, actionName, activityDay, resultName } from './activity.js';
import { createRestart } from './restart.js';
import { createProviders } from './providers.js';
import { createBackups } from './backups.js';
import { createBackupsView } from './backups-view.js';

const PROVIDER_LOGIN = true;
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
    if (!signedIn) document.title = 'Nova · Entrar';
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
    if (!signedIn && wasSignedIn) {
      poller.pause(); clearTimeout(deviceTimer); deviceRouteActive = false;
      deviceFlow.closePwa();
      restartFlow.stop(); restartActive = false; activityActive = false;
      backupsFlow.stop(); backupsActive = false;
      clearTimeout(providerTimer); providerActive = false;
      providerFlow.reset();
      providerView = null;
      providerSignature = '';
      providerLastState = undefined;
      pairAddress = '';
      document.querySelectorAll('input').forEach(input => { input.value = ''; });
      byId('page').replaceChildren();
      speech({ title: '', detail: '' });
    }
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
  const homeData = data && !PROVIDER_LOGIN ?
    { ...data, brain: { ...data.brain, provider: null } } : data;
  speech(homeMessage(homeData));
  if (!data) {
    for (const name of ['Nova', 'Cerebro', 'Dispositivos']) page.append(card(name, 'Sin conexión'));
    return;
  }
  document.documentElement.dataset.theme = data.theme === 'gentle' ? 'gentle' : 'pablo';
  page.append(card('Nova', `Versión ${data.version} · En marcha desde ${startedAt(data.started_at)}`, 'inicio'));
  const state = { ready: 'Listo', starting: 'Arrancando', down: 'Sin conexión' }[data.brain.state];
  const detail = PROVIDER_LOGIN ? `${state} · ${providerStatus(data.brain.provider)}` : state;
  page.append(card('Cerebro', detail, 'cerebro'));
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
let brainJob;
function renderBrain(data) {
  brainJob = data.job;
  const page = byId('page');
  const existing = byId('provider-card');
  const keep = existing && (existing.contains(document.activeElement) ||
    ['method', 'confirm-disconnect'].includes(providerView?.state)) &&
    providerSignature === JSON.stringify(providerView);
  if (keep) {
    for (const child of [...page.children]) if (child !== existing) child.remove();
  } else page.replaceChildren();
  page.classList.remove('offline');
  speech(keep && providerView?.state !== 'list' ? providerView.message : brainMessage(data.job));
  const versions = card('Cerebro', `Nova ${data.versions.nova} · Cerebro ${data.versions.brain} · ` +
    `Extensiones ${data.versions.extensions}`);
  if (keep) page.insertBefore(versions, existing);
  else {
    page.append(versions);
    if (PROVIDER_LOGIN) {
      const provider = card('Proveedor', 'Cargando proveedores…');
      provider.id = 'provider-card';
      page.append(provider);
      providerSignature = '';
      if (providerView) renderProvider(providerView);
    }
  }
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
let deviceTimer;
let deviceView;
let pwaSignature = '';
let pairAddress = '';
let deviceRouteActive = false;
const deviceFlow = createDevices({ api, csrf: () => controller.getCsrf(),
  expire: () => controller.expire(), render: renderDevices });
function deviceButton(label, action) {
  const button = element('button', label);
  button.type = 'button';
  button.addEventListener('click', action);
  return button;
}
function renderDevices(view) {
  if (!deviceRouteActive || !signedIn || routeFor(location.hash) !== 'dispositivos') return;
  clearTimeout(deviceTimer);
  const previousDeviceView = deviceView;
  const changed = deviceView !== view.state;
  deviceView = view.state;
  if (view.state === 'list') pairAddress = '';
  const page = byId('page');
  const signature = JSON.stringify([!!view.pwaCode, view.pwaRevision, view.pwaExpired,
    view.pwaNotice, view.pwaOffline, view.pwaGone, view.pwa?.origin]);
  if (!changed && view.state === 'pwa-code' && signature === pwaSignature) {
    const countdown = byId('pwa-countdown');
    if (countdown) countdown.textContent = `Caduca en ${view.pwaCountdown}`;
    return;
  }
  pwaSignature = signature;
  const focused = !changed && page.contains(document.activeElement) ?
    [...page.querySelectorAll('button')].indexOf(document.activeElement) : -1;
  page.replaceChildren(); page.classList.remove('offline');
  speech(view.message);
  if (view.state === 'list') {
    if (view.pwa) page.append(deviceButton('Vincular iPhone', () => deviceFlow.beginPwa()));
    page.append(deviceButton('Vincular un equipo', () => deviceFlow.beginPair()));
    for (const device of view.devices) {
      const row = element('section', '', 'scene-card device-row');
      const state = device.revoked ? 'Quitado' : device.online ? 'Conectado' : 'Desconectado';
      const status = element('span', `● ${state}`, `device-state ${device.online && !device.revoked ?
        'online' : 'disconnected'}`);
      const detail = `${deviceKind(device.kind)} · ${lastSeen(device.last_seen, view.now)}` +
        (device.approver ? ' · Puede aprobar' : '');
      row.append(element('h2', device.name), status, element('p', detail));
      if (!device.revoked) {
        const remove = deviceButton('Quitar', () => deviceFlow.remove(device.id));
        remove.className = 'secondary device-remove'; row.append(remove);
      }
      page.append(row);
    }
    page.append(element('p', 'Quién puede aprobar se cambia desde el servidor.', 'device-hint'));
    deviceTimer = setTimeout(() => {
      if (deviceRouteActive && !document.hidden && deviceFlow.getState() === 'list') {
        deviceFlow.start();
      }
    }, 10000);
  } else if (view.state === 'pwa-code') {
    const row = element('section', '', 'scene-card');
    row.append(element('h2', 'Vincular iPhone'));
    const approval = 'Un dispositivo nuevo no puede aprobar nada hasta que lo permitas con ' +
      'nova approvals allow.';
    if (view.pwaCode) {
      const countdown = element('p', `Caduca en ${view.pwaCountdown}`);
      countdown.id = 'pwa-countdown';
      row.append(element('p', 'Abre Nova en el iPhone y escribe este código.'),
        element('p', view.pwaCode, 'pwa-code'), countdown,
        element('p', view.pwa?.origin || '', 'pwa-origin'), element('p', approval));
      if (view.pwaNotice) row.append(element('p', view.pwaNotice));
      if (view.pwaOffline) row.append(element('p', 'Sin conexión con Nova'));
      row.append(deviceButton('Cancelar código', () => deviceFlow.cancelPwa()));
    } else if (view.pwaNotice) {
      row.append(element('p', view.pwaNotice), element('p', approval));
    } else if (view.pwaGone || view.pwaExpired) {
      row.append(element('p', view.pwaExpired ? 'El código ha caducado.' :
        'El código ya no es válido.'), deviceButton('Crear otro', () => deviceFlow.beginPwa()));
    }
    row.append(deviceButton('Cerrar', () => deviceFlow.closePwa()));
    page.append(row);
  } else if (view.state === 'confirm-remove') {
    const row = card(`¿Quitar ${view.selected.name}?`,
      'Dejará de poder conectarse y habrá que vincularlo otra vez.');
    row.append(deviceButton('Quitar', () => deviceFlow.confirmRemove()),
      deviceButton('Cancelar', () => deviceFlow.back()));
    page.append(row);
  } else if (view.state === 'pair-address' || view.state === 'pair-sending') {
    const row = card('Vincular un equipo', 'Un equipo nuevo no puede aprobar permisos.');
    const form = element('form');
    const label = element('label', 'Dirección del equipo (IP:puerto)', 'field');
    const input = element('input'); input.required = true; input.placeholder = '192.0.2.50:7000';
    input.autocomplete = 'off'; input.disabled = view.state === 'pair-sending';
    input.value = pairAddress;
    label.append(input);
    const submit = element('button', view.state === 'pair-sending' ? 'Buscando…' : 'Continuar');
    submit.type = 'submit'; submit.disabled = view.state === 'pair-sending';
    form.append(label, submit, deviceButton('Cancelar', () => deviceFlow.back()));
    form.addEventListener('submit', event => {
      event.preventDefault();
      pairAddress = input.value;
      deviceFlow.pair(pairAddress);
    });
    row.append(form); page.append(row);
  } else if (view.state === 'pair-fingerprint') {
    const row = card(view.pair.name || 'Equipo', '¿Es la misma que ves en el equipo?');
    const no = deviceButton('No es la misma', () => deviceFlow.cancelPair());
    no.className = 'secondary';
    row.append(element('p', fingerprintGroups(view.pair.fingerprint || ''), 'fingerprint'),
      deviceButton('Sí, es la misma', () => deviceFlow.confirmPair()), no,
      element('p', 'Un equipo nuevo no puede aprobar permisos.'));
    page.append(row);
  } else if (view.state === 'pair-done') {
    const row = card('Equipo vinculado', 'Ya puede conectarse.');
    row.append(deviceButton('Volver a dispositivos', () => deviceFlow.start())); page.append(row);
  } else if (view.state === 'error') {
    const row = card('No ha salido bien', view.message.detail);
    row.append(deviceButton('Reintentar', () => deviceFlow.retry())); page.append(row);
  }
  if (changed && !(deviceView === 'list' && previousDeviceView === undefined)) {
    const target = ['pair-fingerprint', 'confirm-remove'].includes(deviceView) ?
      page.querySelector('h2') :
      page.querySelector('input:not(:disabled), button:not(:disabled), h2');
    if (target) { if (target.tagName === 'H2') target.tabIndex = -1; target.focus(); }
  } else if (focused >= 0) {
    page.querySelectorAll('button')[focused]?.focus();
  }
}
let providerTimer;
let providerActive = false;
let providerView;
let providerSignature = '';
let providerLastState;
const providerFlow = createProviders({ api, csrf: () => controller.getCsrf(),
  expire: () => controller.expire(), render: view => {
    providerView = view;
    if (providerActive && signedIn && routeFor(location.hash) === 'cerebro') renderProvider(view);
  } });
function renderProvider(view) {
  const node = byId('provider-card');
  if (!node) return;
  const signature = JSON.stringify(view);
  clearTimeout(providerTimer);
  if (['working', 'open', 'code', 'device', 'choose'].includes(view.state)) {
    providerTimer = setTimeout(() => {
      if (!providerActive) return;
      if (document.hidden) renderProvider(providerView);
      else providerFlow.refresh();
    }, 2000);
  }
  if (signature === providerSignature) return;
  const changed = providerLastState !== view.state;
  providerLastState = view.state; providerSignature = signature;
  node.replaceChildren(element('h2', 'Proveedor'));
  if (view.restartRequired) {
    node.append(element('p', 'Reinicia Nova para que use el cambio.'));
    const link = element('a', 'Reiniciar Nova'); link.href = '#reiniciar'; node.append(link);
  }
  speech(view.state === 'list' && view.message.title === 'Mi cerebro' ?
    brainMessage(brainJob) : view.message);
  if (view.state === 'list') {
    if (!view.providers.length) node.append(element('p', 'No hay proveedores disponibles.'));
    for (const item of view.providers) {
      node.append(element('p', `${item.name} · ${item.connected ? 'Conectado' : 'No conectado'}`));
      node.append(deviceButton(item.connected ? 'Desconectar' : 'Conectar', () =>
        item.connected ? providerFlow.disconnect(item.id) : providerFlow.select(item.id)));
    }
  } else if (view.state === 'method') {
    node.append(element('p', view.selected.name));
    if (view.message.detail) node.append(element('p', view.message.detail));
    if (view.selected.oauth) node.append(deviceButton('Entrar con mi cuenta', () =>
      providerFlow.connect('oauth')));
    if (view.selected.api_key) {
      const form = element('form');
      const label = element('label', 'Clave de acceso', 'field');
      const input = element('input'); input.type = 'password'; input.autocomplete = 'off';
      input.required = true; label.append(input);
      const submit = element('button', 'Conectar con clave'); submit.type = 'submit';
      form.append(label, submit);
      form.addEventListener('submit', event => {
        event.preventDefault(); const key = input.value; input.value = '';
        providerFlow.connect('api_key', key);
      });
      node.append(form);
    }
    node.append(deviceButton('Cancelar', () => providerFlow.back()));
  } else if (view.state === 'confirm-disconnect') {
    node.append(element('p', `¿Desconectar ${view.selected.name}?`),
      deviceButton('Desconectar', () => providerFlow.confirmDisconnect()),
      deviceButton('Cancelar', () => providerFlow.back()));
  } else if (view.state === 'error') {
    node.append(element('p', view.message.detail), deviceButton('Reintentar', () => providerFlow.refresh()));
  } else {
    if (view.url && ['open', 'device'].includes(view.state)) {
      const link = element('a', `Abrir la página · ${view.url.host}`, 'provider-link');
      link.href = view.url.href; link.target = '_blank'; link.rel = 'noopener noreferrer';
      node.append(link);
    } else if (view.login?.url && ['open', 'device'].includes(view.state)) {
      node.append(element('p', 'La dirección no es válida.'));
    }
    if (view.state === 'device') node.append(element('p', view.login.user_code || '', 'fingerprint'));
    if (view.state === 'choose') {
      for (const option of view.login.options || []) {
        node.append(deviceButton(option.label, () => providerFlow.answer(option.id)));
      }
    }
    if (view.state === 'code' || view.state === 'open') {
      const form = element('form');
      const label = element('label', 'Pega aquí el código o la dirección a la que te ha llevado', 'field');
      const input = element('input'); input.required = true; input.autocomplete = 'off';
      label.append(input);
      const submit = element('button', 'Continuar'); submit.type = 'submit';
      form.append(label, submit);
      form.addEventListener('submit', event => {
        event.preventDefault();
        const value = input.value;
        providerFlow.answer(value, () => { if (input.value === value) input.value = ''; });
      });
      node.append(form);
    }
    if (view.login?.message) node.append(element('p', view.login.message));
    if (view.state !== 'working' || view.login) node.append(deviceButton(
      ['done', 'failed'].includes(view.state) ? 'Volver' : 'Cancelar', () => providerFlow.cancel()));
  }
  if (changed && !['list', 'working'].includes(view.state)) {
    const target = view.state === 'confirm-disconnect' ? node.querySelector('h2') :
      node.querySelector('input, button, a');
    if (target?.tagName === 'H2') target.tabIndex = -1;
    target?.focus();
  }
}
let activityActive = false;
let restartActive = false;
let restartView;
const activityFlow = createActivity({ api, expire: () => controller.expire(),
  render: view => {
    if (!activityActive || !signedIn || routeFor(location.hash) !== 'actividad') return;
    const page = byId('page'); page.replaceChildren(); page.classList.remove('offline');
    speech(view.message);
    if (view.state === 'error') {
      const row = card('Actividad', view.message.detail);
      row.append(deviceButton('Reintentar', () => activityFlow.retry())); page.append(row); return;
    }
    let day;
    for (const item of view.items) {
      const date = activityDay(item.at);
      if (date !== day) { day = date; page.append(element('h2', day, 'activity-day')); }
      const result = resultName(item.action, item.result);
      const time = new Date(item.at * 1000).toLocaleTimeString('es', {
        hour: '2-digit', minute: '2-digit' });
      page.append(card(actionName(item.action), `${time} · ${result} · ${item.address || ''}`));
    }
    if (!view.items.length) page.append(card('Actividad', 'Todavía no hay nada que contar.'));
    if (view.more) page.append(deviceButton('Ver más', () => activityFlow.more()));
  } });
let backupsActive = false;
let backupsView;
const backupsFlow = createBackups({ api, csrf: () => controller.getCsrf(),
  expire: () => controller.expire(), render: view => {
    if (backupsActive && signedIn && routeFor(location.hash) === 'copias') backupsView.render(view);
  } });
const restartFlow = createRestart({ api, csrf: () => controller.getCsrf(),
  expire: message => controller.expire(message),
  render: view => {
    if (!restartActive || !signedIn || routeFor(location.hash) !== 'reiniciar') return;
    const changed = restartView !== view.state;
    restartView = view.state;
    const page = byId('page'); page.replaceChildren(); page.classList.remove('offline');
    speech(view.message);
    if (view.state === 'confirm') {
      const row = card('Reiniciar Nova', view.running.length ?
        'Se interrumpirá lo siguiente:' : 'Ahora no estoy haciendo nada.');
      for (const item of view.running) row.append(element('p', item.name));
      row.append(deviceButton('Reiniciar ahora', () => restartFlow.confirm()),
        deviceButton('Cancelar', () => { location.hash = 'inicio'; }));
      page.append(row);
    } else if (view.state === 'error') {
      const row = card('Reiniciar Nova', view.message.detail);
      row.append(deviceButton('Reintentar', () => restartFlow.start())); page.append(row);
    } else if (view.state === 'unconfirmed') {
      const row = card('Reiniciar Nova', view.message.detail);
      row.append(deviceButton('Comprobar otra vez', () => restartFlow.checkAgain()));
      page.append(row);
    } else {
      page.append(card(view.message.title, view.message.detail));
    }
    if (changed) {
      const target = view.state === 'confirm' ? page.querySelector('h2') :
        page.querySelector('button, h2');
      if (target) { if (target.tagName === 'H2') target.tabIndex = -1; target.focus(); }
    }
  } });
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
  document.title = `Nova · ${{ inicio: 'Inicio', dispositivos: 'Dispositivos', cerebro: 'Cerebro',
    actividad: 'Actividad', copias: 'Copias', reiniciar: 'Reiniciar' }[current]}`;
  if (current !== 'copias' && backupsActive) { backupsFlow.stop(); backupsActive = false; }
  if (PROVIDER_LOGIN && current === 'cerebro' && !providerActive) {
    providerActive = true; providerView = null; providerLastState = undefined; brainJob = null;
    providerFlow.start();
  } else if (current !== 'cerebro') {
    providerActive = false; clearTimeout(providerTimer);
  }
  byId('scene').classList.toggle('brain-page', current === 'cerebro');
  byId('scene').classList.toggle('compact-page', current !== 'inicio');
  if (current === 'dispositivos') {
    activityActive = false;
    if (restartActive) { restartFlow.stop(); restartActive = false; }
    poller.pause();
    if (!deviceRouteActive) {
      deviceRouteActive = true; deviceView = undefined;
      return deviceFlow.start();
    }
    return;
  }
  if (deviceRouteActive) {
    deviceRouteActive = false;
    deviceFlow.closePwa();
  }
  clearTimeout(deviceTimer);
  if (current !== 'actividad') activityActive = false;
  if (current !== 'reiniciar' && restartActive) { restartFlow.stop(); restartActive = false; }
  if (current === 'copias') {
    poller.pause();
    if (!backupsActive) {
      backupsActive = true;
      const page = byId('page'); page.replaceChildren(); page.classList.remove('offline');
      backupsView = createBackupsView({ page, element, card, button: deviceButton, speech,
        flow: backupsFlow });
      return backupsFlow.open();
    }
    return;
  }
  if (current === 'actividad') {
    poller.pause();
    if (!activityActive) { activityActive = true; return activityFlow.start(); }
    return;
  }
  if (current === 'reiniciar') {
    poller.pause();
    if (!restartActive) {
      restartActive = true; restartView = null;
      return restartFlow.start();
    }
    return;
  }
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
  byId('menu').hidden = true;
  document.querySelectorAll('.menu-toggle').forEach(item => item.setAttribute('aria-expanded', 'false'));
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
document.addEventListener('keydown', event => {
  if (event.repeat && event.target?.tagName === 'BUTTON' &&
      (event.key === 'Enter' || event.key === ' ')) event.preventDefault();
  closeMenuOnEscape(event, byId('menu'), menuTrigger, document.querySelectorAll('.menu-toggle'));
});
byId('logout').addEventListener('click', () => { byId('menu').hidden = true; controller.logout(); });
window.addEventListener('hashchange', navigate);
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) {
    if (providerActive && ['list', 'working', 'open', 'code', 'device', 'choose']
      .includes(providerView?.state)) providerFlow.refresh();
    if (deviceRouteActive && deviceFlow.getState() === 'list') deviceFlow.start();
    else refresh();
  } else { poller.pause(); clearTimeout(deviceTimer); }
});
const balloon = byId('balloon');
const speechBox = document.querySelector('.speech');
new ResizeObserver(() => {
  const width = speechBox.offsetWidth;
  const height = speechBox.offsetHeight;
  balloon.setAttribute('viewBox', `0 0 ${width} ${height + 40}`);
  balloon.querySelector('path').setAttribute('d', balloonPath(width, height, true));
}).observe(speechBox);
controller.start();
