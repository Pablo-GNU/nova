export function createDevices({ api, render, now = () => new Date(), csrf = () => null,
  expire = () => {} }) {
  let state = 'list';
  let devices = [];
  let selected;
  let pair;
  let busy = false;
  let retryAction;
  const show = (next, message) => {
    state = next;
    render({ state, devices, selected, pair, message: message || deviceMessage(devices), now: now() });
  };
  const problem = detail => ({ title: 'No ha salido bien.', detail });
  const offline = action => {
    retryAction = action;
    show('error', { title: 'No puedo hablar con Nova.', detail: 'Comprueba la conexión.' });
  };
  async function run(action, onResult, retry = () => start()) {
    if (busy) return;
    busy = true;
    try {
      const result = await action();
      if (result.status === 401) return expire();
      onResult(result);
    } catch { offline(retry); }
    finally { busy = false; }
  }
  async function start() {
    await run(() => api.devices(), result => {
      if (result.status !== 200 || !Array.isArray(result.data?.devices)) return offline(start);
      devices = result.data.devices;
      show('list');
    }, start);
  }
  return {
    start,
    getState: () => state,
    remove(id) {
      if (busy || state !== 'list') return;
      selected = devices.find(device => device.id === id);
      if (selected) show('confirm-remove', { title: '¿Quito este equipo?', detail: selected.name });
    },
    back() { if (!busy) show('list'); },
    async confirmRemove() {
      if (busy || state !== 'confirm-remove') return;
      await run(() => api.removeDevice(selected.id, selected.name, csrf()), result => {
        if (result.status === 204) {
          devices = devices.filter(device => device.id !== selected.id);
          show('list');
        } else if (result.status === 409 && result.data?.error === 'children') {
          show('confirm-remove', problem('Primero quita los equipos que dependen de este.'));
        } else if (result.status === 409 && result.data?.error === 'changed') {
          show('confirm-remove', problem('El nombre ha cambiado. Vuelve a cargar los equipos.'));
        } else if (result.status === 404) {
          show('confirm-remove', problem('Ese equipo ya no está aquí.'));
        } else offline(start);
      });
    },
    beginPair() {
      if (!busy && state === 'list') show('pair-address', {
        title: 'Vamos a vincular un equipo.', detail: 'Escribe la dirección que aparece en el equipo.'
      });
    },
    async pair(address) {
      if (busy || state !== 'pair-address') return;
      show('pair-sending', { title: 'Estoy buscando el equipo…', detail: 'Un momento.', thinking: true });
      await run(() => api.pair(address, csrf()), result => {
        if (result.status === 202 && result.data?.request &&
            typeof result.data.fingerprint === 'string' && result.data.fingerprint.trim()) {
          pair = result.data;
          show('pair-fingerprint', { title: 'Compara la huella.',
            detail: '¿Es la misma que ves en el equipo?' });
        } else if (result.status === 202) {
          show('pair-address', problem('El equipo no ha enviado una huella válida.'));
        } else if (result.status === 422) {
          const detail = { unreachable: 'No puedo conectar con ese equipo.',
            invalid: 'La dirección no es válida.', already: 'Ese equipo ya está vinculado.'
          }[result.data?.error] || 'No se pudo vincular el equipo.';
          show('pair-address', problem(detail));
        } else offline(() => { show('pair-address'); });
      }, () => { show('pair-address'); });
    },
    async confirmPair() {
      if (busy || state !== 'pair-fingerprint') return;
      await run(() => api.pairConfirm(pair.request, csrf()), result => {
        if (result.status === 200) show('pair-done', { title: 'Equipo vinculado.',
          detail: 'Ya puede conectarse.' });
        else if (result.status === 409) {
          const message = result.data?.error === 'changed' ? {
            title: 'Ese no es el mismo equipo.',
            detail: 'La huella ha cambiado y no lo he registrado. ' +
              'Si ese equipo dice que está vinculado, reinicia su vinculación.'
          } : result.data?.error === 'busy' ? {
            title: 'Ahora no puedo vincularlo.',
            detail: 'Hay otra vinculación en marcha con ese equipo. Prueba en un momento.'
          } : problem('La solicitud ha caducado.');
          show('error', message); retryAction = start;
        } else if (result.status === 422 && result.data?.error === 'unreachable') {
          show('error', problem('No puedo conectar con ese equipo.')); retryAction = start;
        } else if (result.status === 422 && result.data?.error === 'invalid') {
          show('error', { title: 'Ese equipo no se puede vincular así.',
            detail: 'No es del tipo que esperaba. Reinicia su vinculación y prueba otra vez.' });
          retryAction = start;
        } else offline(start);
      });
    },
    async cancelPair() {
      if (busy || state !== 'pair-fingerprint') return;
      await run(() => api.pairCancel(pair.request, csrf()), result => {
        if (result.status === 200 || result.status === 204) show('list');
        else offline(start);
      });
    },
    retry() { if (!busy && state === 'error') return retryAction?.(); }
  };
}

export function deviceMessage(devices) {
  if (!devices.some(device => !device.revoked)) return {
    title: 'Todavía no hay equipos.', detail: 'Vincula el primero cuando quieras.'
  };
  const count = devices.filter(device => !device.revoked && device.online).length;
  const missing = devices.filter(device => !device.revoked && !device.online)
    .map(device => device.name);
  return {
    title: `Tengo ${count} ${count === 1 ? 'equipo conectado' : 'equipos conectados'}.`,
    detail: missing.length ? `Falta por conectar: ${missing.join(', ')}.` : 'Todos están aquí.'
  };
}
export function deviceKind(kind) {
  return { node: 'Ordenador', control: 'Móvil o app', terminal: 'Placa' }[kind] || 'Equipo';
}
export function fingerprintGroups(fingerprint) {
  return (fingerprint.replace(/\s/g, '').match(/.{1,4}/g) || []).join(' ');
}
export function lastSeen(timestamp, now = new Date()) {
  if (timestamp == null) return 'Nunca';
  const date = new Date(timestamp * 1000);
  const minutes = Math.max(0, Math.floor((now.getTime() - date.getTime()) / 60000));
  if (minutes < 1) return 'hace un momento';
  if (minutes < 60) return `hace ${minutes} ${minutes === 1 ? 'minuto' : 'minutos'}`;
  const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
  const time = `${String(date.getHours()).padStart(2, '0')}:` +
    String(date.getMinutes()).padStart(2, '0');
  if (date.toDateString() === yesterday.toDateString()) return `ayer a las ${time}`;
  if (date.toDateString() === now.toDateString()) return `hoy a las ${time}`;
  return `el ${date.toLocaleDateString('es')} a las ${time}`;
}
