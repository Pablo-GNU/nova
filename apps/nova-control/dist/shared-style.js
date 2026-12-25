(function(root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.SharedStyle = api;
})(typeof window === 'undefined' ? null : window, function() {
  function createStyle({read, write, apply, invoke, error}) {
    let value = read() === 'gentleman' ? 'gentleman' : 'linux-1';
    let online = false, legacy = false, revision = 0, epoch = 0, busy = false;
    function set(next) { value = next; write(value); apply(value); }
    function fromCore(avatar) { return avatar === 'pablo' ? 'linux-1' : avatar === 'gentleman' ? 'gentleman' : null; }
    function changed(payload) {
      const next = fromCore(payload && payload.avatar);
      if (next) { revision++; set(next); }
    }
    async function connected() {
      online = true; legacy = false;
      const connection = ++epoch, before = revision;
      try {
        const avatar = await invoke('style_get');
        if (connection === epoch && before === revision) changed({avatar});
      } catch (e) {
        if (connection === epoch && String(e).includes('unsupported')) legacy = true;
      }
    }
    function offline() { online = false; epoch++; }
    async function toggle() {
      if (busy) return;
      const previous = value, next = value === 'gentleman' ? 'linux-1' : 'gentleman';
      const before = ++revision, connection = epoch;
      set(next); error('');
      if (legacy) return;
      if (!online) { set(previous); error('Sin conexión: no se pudo cambiar el avatar.'); return; }
      busy = true;
      try {
        const avatar = await invoke('style_set', {avatar:next === 'linux-1' ? 'pablo' : next});
        if (before === revision && connection === epoch) { const result = fromCore(avatar); if (result) set(result); }
      } catch (e) {
        if (before === revision) { set(previous); error('No se pudo cambiar el avatar.'); }
      } finally { busy = false; }
    }
    return {connected, offline, changed, toggle};
  }
  return {createStyle};
});
