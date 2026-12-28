(function () {
  'use strict';
  const installed = navigator.standalone === true || window.matchMedia('(display-mode: standalone)').matches;
  const supported = installed && 'PushManager' in window && 'Notification' in window && 'serviceWorker' in navigator;
  const panel = document.getElementById('settings-panel-general');
  if (!panel) return;
  const section = document.createElement('section');
  section.className = 'nova-notify';
  const heading = document.createElement('h3'); heading.textContent = 'Avisos en este iPhone';
  const button = document.createElement('button'); button.type = 'button'; button.className = 'comic-button nova-notify-button';
  const status = document.createElement('p'); status.className = 'conversation-caption'; status.setAttribute('role', 'status'); status.setAttribute('aria-live', 'polite');
  section.append(heading, button, status); panel.appendChild(section);
  let active = false, busy = false, card, firstReady = false;
  const invoke = (command, args) => window.__TAURI__.core.invoke(command, args);
  const registration = 'serviceWorker' in navigator ? navigator.serviceWorker.register('/sw.js').then(() => navigator.serviceWorker.ready) : Promise.reject();
  registration.catch(() => {});
  function render(error) {
    button.textContent = active ? 'Desactivar' : 'Activar';
    button.hidden = !supported || Notification.permission === 'denied';
    button.disabled = !supported || busy;
    status.textContent = !supported ? 'Para recibir avisos, añade Nova a la pantalla de inicio.' :
      Notification.permission === 'denied' ? 'Bloqueados: actívalos en Ajustes del iPhone, en Notificaciones, Nova.' :
      error ? 'No se pudieron activar. Inténtalo de nuevo.' : active ? 'Activados' : 'Desactivados';
  }
  function keyBytes(key) {
    const raw = atob(key.replace(/-/g, '+').replace(/_/g, '/') + '='.repeat ( (4 - key.length % 4) % 4));
    return Uint8Array.from(raw, c => c.charCodeAt(0));
  }
  async function subscribe() {
    const reg = await registration;
    const key = keyBytes(await invoke('push_key', {}));
    let sub = await reg.pushManager.getSubscription();
    if (sub) {
      const old = sub.options && sub.options.applicationServerKey;
      const bytes = old ? new Uint8Array(old) : null;
      if (!bytes || bytes.length !== key.length || bytes.some((byte, i) => byte !== key[i])) { await sub.unsubscribe(); sub = null; }
    }
    if (!sub) sub = await reg.pushManager.subscribe({userVisibleOnly: true, applicationServerKey: key});
    try { await invoke('push_subscribe', {subscription: sub.toJSON()}); }
    catch (error) { await sub.unsubscribe(); throw error; }
    active = true; render();
    try { localStorage.setItem('nova-notify-enabled', '1'); } catch (_) { /* Storage is optional. */ }
  }
  function activate() {
    if (busy || !supported) return;
    busy = true; render();
    let permission;
    try { permission = Notification.requestPermission(); }
    catch (_) { busy = false; render(true); return; }
    (async () => {
      let failed = false;
      try { if (await permission === 'granted') await subscribe(); }
      catch (_) { active = false; failed = true; }
      finally { busy = false; render(failed); }
    })();
  }
  button.addEventListener('click', () => {
    if (busy) return;
    if (!active) { activate(); return; }
    busy = true; render();
    (async () => {
      try {
        await invoke('push_unsubscribe', {});
        const sub = await (await registration).pushManager.getSubscription();
        if (sub) await sub.unsubscribe();
        active = false;
        try { localStorage.removeItem('nova-notify-enabled'); } catch (_) { /* Storage is optional. */ }
        render();
      } catch (_) { render(true); }
      finally { busy = false; button.disabled = !supported; }
    })();
  });
  function showCard() {
    let dismissed = false;
    try { dismissed = !!localStorage.getItem('nova-notify-dismissed'); } catch (_) { /* Storage is optional. */ }
    if (dismissed || card) return;
    card = document.createElement('div'); card.className = 'nova-notify-card comic-panel';
    const text = document.createElement('p'); text.textContent = '¿Quieres que Nova te avise en el iPhone?';
    const yes = document.createElement('button'); yes.type = 'button'; yes.className = 'comic-button'; yes.textContent = 'Activar';
    const no = document.createElement('button'); no.type = 'button'; no.className = 'comic-button'; no.textContent = 'Ahora no';
    yes.addEventListener('click', () => { card.remove(); card = null; activate(); });
    no.addEventListener('click', () => { try { localStorage.setItem('nova-notify-dismissed', '1'); } catch (_) { /* Storage is optional. */ } card.remove(); card = null; });
    card.append(text, yes, no); document.body.appendChild(card);
  }
  render();
  if (supported) registration.then(async reg => { active = Notification.permission === 'granted' && !!(await reg.pushManager.getSubscription()); render(); }).catch(() => render(true));
  window.__TAURI__.event.listen('nova-pwa-ready', async () => {
    if (firstReady || !supported) return;
    firstReady = true;
    if (Notification.permission === 'default') { showCard(); return; }
    if (Notification.permission !== 'granted') return;
    try {
      const sub = await (await registration).pushManager.getSubscription();
      if (sub) {
        active = true; render();
        await invoke('push_subscribe', {subscription: sub.toJSON()});
        try { localStorage.setItem('nova-notify-enabled', '1'); } catch (_) { /* Storage is optional. */ }
      }
      else {
        let enabled = false;
        try { enabled = localStorage.getItem('nova-notify-enabled') === '1'; } catch (_) { /* Storage is optional. */ }
        if (enabled && !busy) {
          busy = true; render();
          try { await subscribe(); render(); }
          finally { busy = false; button.disabled = !supported; }
        }
      }
    } catch (_) { firstReady = false; render(true); }
  });
  if ('serviceWorker' in navigator) navigator.serviceWorker.addEventListener('message', event => {
    if (event.data?.type === 'nova-open') {
      const {type, ...detail} = event.data;
      window.dispatchEvent(new CustomEvent('nova-pwa-open', {detail}));
      window.novaPwa.openUrl(event.data.url);
    } else if (event.data?.type === 'nova-resubscribe' && supported && Notification.permission === 'granted' && !busy) {
      busy = true; render();
      subscribe().catch(() => { active = false; render(true); }).finally(() => { busy = false; button.disabled = !supported; });
    }
  });
  function clearBadge() { if (document.visibilityState === 'visible' && navigator.clearAppBadge) Promise.resolve(navigator.clearAppBadge()).catch(() => {}); }
  document.addEventListener('visibilitychange', clearBadge); clearBadge();
})();
