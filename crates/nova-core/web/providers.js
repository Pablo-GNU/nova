export function safeProviderUrl(value) {
  try {
    const url = new URL(value);
    if (url.protocol !== 'https:' || url.username || url.password) return null;
    return { href: url.href, host: url.host };
  } catch { return null; }
}
export function createProviders({ api, render, csrf = () => null, expire = () => {} }) {
  let providers = [], login = null, selected = null, state = 'list', busy = false;
  let restartRequired = false;
  let message, poll, queued = false, generation = 0;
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
    render({ state, providers, login, selected, message, restartRequired,
      url: safeProviderUrl(login?.url) });
  }
  async function fetchState(current, text, listText) {
    const result = await api.providers();
    if (current !== generation) return;
    if (result.status === 401) { expire(); return; }
    if (result.status === 409 && result.data?.error === 'busy') { show('working'); return; }
    if (result.status !== 200 || !Array.isArray(result.data?.providers)) throw Error('unavailable');
    providers = result.data.providers; login = result.data.login;
    restartRequired = result.data.restart_required === true;
    const next = login?.state;
    const nextState = ['working', 'open', 'code', 'device', 'choose', 'done', 'failed']
      .includes(next) ? next : 'list';
    show(nextState, nextState === 'list' && listText ? listText : text);
  }
  async function run(action) {
    if (busy) return;
    busy = true;
    const current = generation;
    try { await action(current); } catch { if (current === generation) show('error'); }
    finally { if (current === generation) busy = false; }
  }
  function refresh() {
    if (busy) return poll;
    const current = generation;
    const pending = run(fetchState);
    poll = pending;
    pending.finally(() => { if (current === generation && poll === pending) poll = null; });
    return pending;
  }
  async function afterPoll(action) {
    if (queued || (busy && !poll)) return;
    const current = generation;
    if (poll) {
      queued = true;
      await poll;
      if (current !== generation) return;
      queued = false;
    }
    return run(action);
  }
  async function post(action, kind, current) {
    const result = await action();
    if (current !== generation) return;
    if (result.status === 401) { expire(); return; }
    if (result.status === 422 || result.status === 409) {
      const details = {
        connect: ['Esa clave no me sirve.', 'Ya hay otra conexión en marcha.'],
        answer: ['Ese código no me sirve.', 'La conexión ha cambiado.'],
        cancel: ['No he podido cancelar la conexión.', 'La conexión ha cambiado.'],
        logout: ['No he podido desconectar el proveedor.', 'No puedo desconectarlo ahora.']
      };
      const text = { title: 'No ha salido bien.',
        detail: details[kind][result.status === 422 ? 0 : 1] };
      if (kind === 'answer' || kind === 'cancel') await fetchState(current, text);
      else show(kind === 'connect' ? 'method' : 'confirm-disconnect', text);
      return;
    }
    if (result.status < 200 || result.status >= 300) throw Error('unavailable');
    const listText = kind === 'logout' ? { title: 'Ya no uso ese proveedor.', detail: '' } : null;
    await fetchState(current, undefined, listText);
  }
  return {
    start: refresh, refresh,
    reset() {
      generation++;
      providers = []; login = null; selected = null; state = 'list'; restartRequired = false;
      message = undefined; busy = false; poll = null; queued = false;
    },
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
      await run(async current => {
        show('working');
        await post(() => api.providerLogin(id, method, method === 'api_key' ? key : undefined, csrf()),
          'connect', current);
      });
    },
    answer(value, onSent = () => {}) {
      if (!login || !['open', 'code', 'choose'].includes(state)) return;
      const id = login.id;
      return afterPoll(async current => {
        onSent();
        show('working');
        await post(() => api.providerAnswer(id, value, csrf()), 'answer', current);
      });
    },
    cancel() {
      if (!login || ['done', 'failed'].includes(state)) {
        if (!busy) { login = null; show('list'); }
        return;
      }
      const id = login.id;
      return afterPoll(current => post(() => api.providerCancel(id, csrf()), 'cancel', current));
    },
    disconnect(id) {
      if (busy || login && !['done', 'failed'].includes(login.state)) return;
      selected = providers.find(provider => provider.id === id && provider.connected);
      if (selected) show('confirm-disconnect');
    },
    confirmDisconnect() {
      if (busy || state !== 'confirm-disconnect') return;
      return run(current => post(() => api.providerLogout(selected.id, csrf()), 'logout', current));
    },
    back() { if (!busy) { login = null; show('list'); } }
  };
}
