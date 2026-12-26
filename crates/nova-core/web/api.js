export function createApi(fetchRequest = fetch) {
  async function request(path, options) {
    const response = await fetchRequest(path, options);
    let data;
    try { data = await response.json(); } catch { data = null; }
    return { status: response.status, data };
  }
  return {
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
