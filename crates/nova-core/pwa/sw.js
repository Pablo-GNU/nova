self.addEventListener('install', event => event.waitUntil(self.skipWaiting()));
self.addEventListener('activate', event => event.waitUntil(self.clients.claim()));
self.addEventListener('push', event => {
  event.waitUntil((async () => {
    let payload = {};
    try { payload = event.data ? event.data.json() : {}; } catch (_) { /* Invalid payload. */ }
    if (!payload || typeof payload !== 'object' || Array.isArray(payload)) payload = {};
    const options = { body: typeof payload.body === 'string' && payload.body || 'Tienes algo pendiente.', icon: '/icon-192.png', data: payload };
    if (typeof payload.tag === 'string' && payload.tag) options.tag = payload.tag;
    if (typeof payload.silent === 'boolean') options.silent = payload.silent;
    if (typeof payload.count === 'number' && self.navigator?.setAppBadge) {
      try { await self.navigator.setAppBadge(payload.count); } catch (_) { /* Optional capability. */ }
    }
    await self.registration.showNotification(typeof payload.title === 'string' && payload.title || 'Nova', options);
  })());
});
self.addEventListener('notificationclick', event => {
  event.notification.close();
  event.waitUntil((async () => {
    const url = 'nova://notifications';
    const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    const client = windows.find(window => new URL(window.url).origin === self.location.origin);
    if (client) {
      await client.focus();
      client.postMessage({ type: 'nova-open', url });
    } else await self.clients.openWindow('/?open=' + encodeURIComponent(url));
  })());
});
self.addEventListener('pushsubscriptionchange', event => {
  event.waitUntil((async () => {
    const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: true });
    for (const client of windows) client.postMessage({ type: 'nova-resubscribe' });
  })());
});
