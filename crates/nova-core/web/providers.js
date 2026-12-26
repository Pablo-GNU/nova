export function safeProviderUrl(value) {
  try {
    const url = new URL(value);
    if (url.protocol !== 'https:' || url.username || url.password) return null;
    return { href: url.href, host: url.host };
  } catch { return null; }
}
export function createProviders({ api, render, csrf = () => null, expire = () => {} }) {
  let providers = [], login = null, selected = null, state = 'list', busy = false;
  let message;
  function show(next, text) {
    state = next;
    message = text || ({
      list: { title: 'Mi cerebro', detail: 'Aquí puedes cuidar de mi cerebro.' },
      method: { title: 'Vamos a conectar.', detail: 'Elige cómo quieres entrar.' },
      working: { title: 'Estoy trabajando…', detail: 'Un momento.', thinking: true },
      open: { title: 'Abre esta página y entra con tu cuenta.', detail: '' },
      code: { title: 'Pégame aquí lo que te ha dado.', detail: '' },
      device: { title: 'Abre esta página y entra con tu cuenta.', detail: 'Escribe el código.' },
      choose: { title: 'Elige una opción.', detail: '' },
      done: { title: 'Ya estoy conectado.', detail: '' },
      failed: { title: 'No ha salido bien. Probamos otra vez cuando quieras.', detail: '' },
      error: { title: 'No puedo hablar con Nova.', detail: 'Comprueba la conexión.' },
      'confirm-disconnect': { title: '¿Desconecto este proveedor?', detail: '' }
    }[next]);
    render({ state, providers, login, selected, message, url: safeProviderUrl(login?.url) });
  }
  async function fetchState() {
    const result = await api.providers();
    if (result.status === 401) { expire(); return; }
    if (result.status !== 200 || !Array.isArray(result.data?.providers)) throw Error('unavailable');
    providers = result.data.providers; login = result.data.login;
    const next = login?.state;
    show(['working', 'open', 'code', 'device', 'choose', 'done', 'failed'].includes(next) ?
      next : 'list');
  }
  async function run(action) {
    if (busy) return;
    busy = true;
    try { await action(); } catch { show('error'); } finally { busy = false; }
  }
  async function post(action) {
    const result = await action();
    if (result.status === 401) { expire(); return; }
    if (result.status === 422 || result.status === 409) {
      const detail = result.status === 422 ? 'Esa clave no me sirve.' :
        'Ya hay otra conexión en marcha.';
      show(selected ? 'method' : 'failed', { title: 'No ha salido bien.', detail });
      return;
    }
    if (result.status < 200 || result.status >= 300) throw Error('unavailable');
    await fetchState();
  }
  return {
    start: () => run(fetchState), refresh: () => run(fetchState),
    select(id) {
      if (busy || login && !['done', 'failed'].includes(login.state)) return;
      selected = providers.find(provider => provider.id === id);
      if (selected) show('method');
    },
    async connect(method, key) {
      if (busy || state !== 'method' || !selected ||
          !['oauth', 'api_key'].includes(method) || !selected[method]) return;
      if (method === 'api_key' && (!key || key.startsWith('!'))) {
        show('method', { title: 'No ha salido bien.', detail: 'Esa clave no es válida.' }); return;
      }
      const id = selected.id;
      await run(async () => {
        show('working');
        await post(() => api.providerLogin(id, method, method === 'api_key' ? key : undefined, csrf()));
      });
    },
    answer(value) {
      if (busy || !login || !['open', 'code', 'choose'].includes(state)) return;
      const id = login.id;
      return run(async () => { show('working'); await post(() => api.providerAnswer(id, value, csrf())); });
    },
    cancel() {
      if (busy) return;
      if (!login || ['done', 'failed'].includes(state)) { login = null; show('list'); return; }
      const id = login.id;
      return run(() => post(() => api.providerCancel(id, csrf())));
    },
    disconnect(id) {
      if (busy || login && !['done', 'failed'].includes(login.state)) return;
      selected = providers.find(provider => provider.id === id && provider.connected);
      if (selected) show('confirm-disconnect');
    },
    confirmDisconnect() {
      if (busy || state !== 'confirm-disconnect') return;
      return run(() => post(() => api.providerLogout(selected.id, csrf())));
    },
    back() { if (!busy) { login = null; show('list'); } }
  };
}
