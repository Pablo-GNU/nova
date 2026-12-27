export function actionName(action) {
  return { login: 'Entrada', logout: 'Salida', brain_update: 'Actualización del cerebro',
    brain_update_end: 'Actualización del cerebro',
    extensions: 'Actualización de extensiones', upgrade: 'Cambio de versión',
    restart: 'Reinicio de Nova', device_paired: 'Equipo vinculado',
    device_removed: 'Equipo quitado', device_pair_start: 'Vincular un equipo',
    provider_login: 'Conexión con un proveedor',
    provider_login_end: 'Conexión con un proveedor',
    provider_connected: 'Proveedor conectado', provider_disconnected: 'Proveedor desconectado'
  }[action] || 'Otra acción';
}
export function resultName(action, result) {
  if (action === 'brain_update_end') return { ok: 'Terminada', failed: 'Fallida' }[result] || '';
  if (action === 'provider_login_end') {
    return { ok: 'Conectado', failed: 'No conectado' }[result] || '';
  }
  if ((action === 'brain_update' || action === 'provider_login') && result === 'ok') {
    return 'Empezada';
  }
  return { ok: 'Hecho', failed: 'No salió bien', refused: 'Rechazado' }[result] || '';
}
export function activityDay(at) {
  return new Date(at * 1000).toLocaleDateString('es', {
    day: 'numeric', month: 'long', year: 'numeric'
  });
}
export function createActivity({ api, render, expire = () => {} }) {
  let items = [], more = false, busy = false, retryMore = false;
  function show(state) {
    render({ state, items, more, message: state === 'error' ? {
      title: 'No puedo hablar con Nova.', detail: 'Comprueba la conexión.'
    } : { title: 'Esto es lo que has hecho.',
      detail: 'Lo que se ha tocado desde esta web, y desde dónde.' } });
  }
  async function load(append) {
    if (busy) return;
    busy = true;
    try {
      const result = await api.activity(append ? items.at(-1)?.id : undefined);
      if (result.status === 401) return expire();
      if (result.status !== 200 || !Array.isArray(result.data?.items)) throw Error('unavailable');
      items = append ? [...items, ...result.data.items] : result.data.items;
      more = result.data.more;
      show('list');
    } catch { retryMore = append; show('error'); }
    finally { busy = false; }
  }
  return { start: () => load(false), more: () => more ? load(true) : undefined,
    retry: () => load(retryMore) };
}
