export function createApi(fetchRequest = fetch) {
  async function request(path, options) {
    const response = await fetchRequest(path, options);
    let data;
    try { data = await response.json(); } catch { data = null; }
    return { status: response.status, data };
  }
  function post(path, body, csrf) {
    return request(path, { method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Nova-CSRF': csrf },
      body: JSON.stringify(body) });
  }
  return {
    providers: () => request('/api/providers'),
    providerLogin: (provider, method, key, csrf) => post('/api/providers/login',
      key === undefined ? { provider, method } : { provider, method, key }, csrf),
    providerAnswer: (id, value, csrf) => post('/api/providers/answer', { id, value }, csrf),
    providerCancel: (id, csrf) => post('/api/providers/cancel', { id }, csrf),
    providerLogout: (provider, csrf) => post('/api/providers/logout', { provider }, csrf),
    activity: before => request(`/api/activity${before == null ? '' :
      `?before=${encodeURIComponent(before)}`}`),
    backups: () => request('/api/backups'),
    backupPassphrase: (current, next, csrf, account) => post('/api/backups/passphrase',
      { ...(current === undefined ? {} : { current }), new: next,
        ...(account === undefined ? {} : { account }) }, csrf),
    backupRun: csrf => post('/api/backups/run', {}, csrf),
    backupDelete: (file, csrf) => post('/api/backups/delete', { file }, csrf),
    restartStatus: () => request('/api/restart'),
    restart: csrf => post('/api/restart', { confirm: true }, csrf),
    devices: () => request('/api/devices'),
    pwaCode: csrf => post('/api/devices/pwa/code', {}, csrf),
    pwaCancel: csrf => post('/api/devices/pwa/cancel', {}, csrf),
    removeDevice: (id, name, csrf) => post('/api/devices/remove', { id, name }, csrf),
    pair: (address, csrf) => post('/api/devices/pair', { address }, csrf),
    pairConfirm: (id, csrf) => post('/api/devices/pair/confirm', { request: id }, csrf),
    pairCancel: (id, csrf) => post('/api/devices/pair/cancel', { request: id }, csrf),
    session: () => request('/api/session'),
    home: () => request('/api/home'),
    brain: () => request('/api/brain'),
    job: (kind, csrf) => request('/api/brain/job', {
      method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Nova-CSRF': csrf },
      body: JSON.stringify({ kind })
    }),
    login: (user, password) => request('/api/login', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ user, password })
    }),
    logout: csrf => request('/api/logout', { method: 'POST', headers: { 'X-Nova-CSRF': csrf } })
  };
}
