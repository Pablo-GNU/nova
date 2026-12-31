(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.TimeZone = api;
    const {invoke} = root.__TAURI__.core, {listen} = root.__TAURI__.event;
    const before = api.revision();
    Promise.resolve(listen('time-zone-changed', event => api.update(event.payload))).then(() =>
      invoke('time_zone_get').then(value => { if (before === api.revision()) api.update(value); })
    ).catch(() => {});
  }
})(typeof window === 'undefined' ? null : window, function () {
  let effective = 'Europe/Madrid', snapshot = null, revision = 0;
  const listeners = new Set();
  return {
    get: () => effective,
    snapshot: () => snapshot,
    revision: () => revision,
    subscribe(fn) { listeners.add(fn); return () => listeners.delete(fn); },
    update(value) {
      if (!value || typeof value.effective !== 'string' || typeof value.setting !== 'string' || !['manual','location','server','default'].includes(value.source)) return false;
      try { new Intl.DateTimeFormat('es', {timeZone:value.effective}); } catch (_) { return false; }
      effective = value.effective; snapshot = value; revision++;
      for (const fn of listeners) fn(value);
      return true;
    }
  };
});
