const errors = {
  invalid: 'Revisa los datos.',
  wrong_passphrase: 'La contraseña actual no es correcta.',
  wrong_account: 'Tu contraseña de esta web no es correcta.',
  not_configured: 'Primero activa las copias con una contraseña.',
  busy: 'Ya hay una copia en marcha.',
  not_found: 'Esa copia ya no existe.',
  last_copy: 'No se puede borrar la única copia.'
};
const fallback = 'No he podido hacerlo. Vuelve a intentarlo.';
const network = 'No puedo hablar con Nova.';

export function createBackups({ api, render, expire = () => {}, csrf = () => null,
  setTimer = setTimeout, clearTimer = clearTimeout }) {
  let loading = false, data = null, message = null, error = null, busy = null;
  let confirming = null, generation = 0, timer = null, readId = 0, expired = false;
  function show() { render({ loading, data, message, error, busy, confirming }); }
  function cancelTimer() { if (timer !== null) clearTimer(timer); timer = null; }
  function schedule() {
    cancelTimer();
    timer = setTimer(() => { timer = null; return load(generation); }, 2000);
  }
  function reject(result) {
    if (result.status === 401) { expired = true; cancelTimer(); expire(); return; }
    error = result.data?.error === 'wait' ? `Demasiados intentos. Espera ${result.data.seconds} segundos.` :
      errors[result.data?.error] || fallback;
  }
  async function load(current, forcePoll = false, preserveError = false) {
    const id = ++readId;
    loading = true; show();
    try {
      const result = await api.backups();
      if (current !== generation || id !== readId) return;
      if (result.status === 401) { expired = true; cancelTimer(); expire(); return; }
      if (result.status !== 200) { reject(result); return; }
      data = result.data;
      if (!preserveError) error = null;
      if (data?.running || forcePoll) schedule(); else cancelTimer();
    } catch { if (current === generation && id === readId) error = network; }
    finally {
      if (current === generation && id === readId) {
        loading = false;
        if (!expired && timer === null && (data?.running || forcePoll)) schedule();
        show();
      }
    }
  }
  async function action(kind, request, success, forcePoll = false) {
    if (busy) return;
    const current = generation;
    busy = kind; error = null; message = null; readId++; loading = false; cancelTimer(); show();
    try {
      const result = await request();
      if (current !== generation) return;
      if (result.status < 200 || result.status >= 300) {
        reject(result);
        if (kind === 'passphrase' && !data?.configured && result.data?.error === 'wrong_passphrase') await load(current, false, true);
        return;
      }
      message = success;
      if (kind === 'delete') confirming = null;
      await load(current, forcePoll && result.status === 202);
    } catch {
      if (current === generation) {
        error = network;
        if (kind === 'passphrase') await load(current, false, true);
      }
    }
    finally {
      if (current === generation) {
        busy = null;
        if (!expired && data?.running && timer === null) schedule();
        show();
      }
    }
  }
  return {
    open() { if (!busy) { expired = false; message = null; cancelTimer(); return load(generation); } },
    stop() { generation++; readId++; cancelTimer(); busy = null; loading = false; confirming = null; },
    async setPassphrase({ current, next, repeat, saved, account }) {
      if (busy) return true;
      error = null; message = null;
      const length = [...next].length;
      if (!data?.configured && !account) error = 'Escribe tu contraseña de esta web.';
      else if (length < 12) error = 'La contraseña necesita al menos 12 caracteres.';
      else if (length > 256) error = 'La contraseña es demasiado larga.';
      else if (repeat !== next) error = 'Las contraseñas no coinciden.';
      else if (saved !== true) error = 'Confirma que has guardado la contraseña fuera de Nova.';
      else if (data?.configured && !current) error = 'Escribe la contraseña actual.';
      if (error) { show(); return true; }
      const configured = !!data?.configured;
      await action('passphrase', () => api.backupPassphrase(configured ? current : undefined, next, csrf(), configured ? undefined : account),
        configured ? 'Contraseña cambiada.' : 'Copias activadas.');
      return true;
    },
    run() { return action('run', () => api.backupRun(csrf()), null, true); },
    askDelete(file) { if (!busy) { confirming = file; show(); } },
    cancelDelete() { if (!busy) { confirming = null; show(); } },
    confirmDelete() {
      if (busy || confirming === null) return;
      const file = confirming;
      return action('delete', () => api.backupDelete(file, csrf()), null);
    }
  };
}

const zone = 'Europe/Madrid';
const calendar = new Intl.DateTimeFormat('en-CA', { timeZone: zone, year: 'numeric', month: '2-digit', day: '2-digit' });
const dateLabel = new Intl.DateTimeFormat('es-ES', { timeZone: zone, day: 'numeric', month: 'long' });
const clock = new Intl.DateTimeFormat('es-ES', { timeZone: zone, hour: '2-digit', minute: '2-digit', hourCycle: 'h23' });
function dayNumber(date) {
  const parts = Object.fromEntries(calendar.formatToParts(date).map(p => [p.type, p.value]));
  return Date.UTC(+parts.year, +parts.month - 1, +parts.day) / 86400000;
}
export function size(bytes) {
  const unit = bytes >= 1024 ** 3 ? 3 : bytes >= 1024 ** 2 ? 2 : 1;
  return `${new Intl.NumberFormat('es-ES', { maximumFractionDigits: 1 }).format(bytes / 1024 ** unit)} ${['', 'KB', 'MB', 'GB'][unit]}`;
}
export function itemLabel(item, now = Date.now()) {
  const date = new Date(item.at * 1000), difference = dayNumber(new Date(now)) - dayNumber(date);
  const day = difference === 0 ? 'hoy' : difference === 1 ? 'ayer' : dateLabel.format(date);
  return { when: `${day} a las ${clock.format(date)}`, size: size(item.bytes),
    kind: item.automatic ? 'Automática' : 'Manual' };
}
export function describe(data, now = Date.now()) {
  const label = data.lastOk && itemLabel(data.lastOk, now);
  return { last: label ? `Última copia: ${label.when} · ${label.size}` : 'Todavía no hay copias.',
    failure: data.lastFailure ? `La última copia falló: ${data.lastFailure.message}` : null,
    warnings: data.lastOk?.warnings || [] };
}
export function downloadHref(file) { return '/api/backups/download?file=' + encodeURIComponent(file); }
