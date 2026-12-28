/* Browser transport for the control pages. */
(function () {
  'use strict';
  const handlers = new Map(), pending = new Map();
  let socket, ready = false, nextId = 1, retry, attempt = 0, stopped = false;
  const delays = [500, 1000, 2000, 5000, 10000];

  function dispatch(name, payload) {
    for (const handler of [...(handlers.get(name) || [])]) {
      try { handler({event:name, payload}); } catch (error) { console.error('Error en el evento', name, error); }
    }
  }
  window.novaPwa = window.novaPwa || {};
  window.novaPwa.sendAudio = bytes => {
    if (!ready || !socket) throw 'Sin conexión';
    socket.send(bytes);
  };
  function terminal(hook, message) {
    const fn = window.novaPwa && window.novaPwa[hook];
    if (typeof fn === 'function') fn();
    else if (document.body) document.body.textContent = message;
  }
  function send(call) {
    clearTimeout(call.timer);
    call.timer = null;
    socket.send(JSON.stringify({id:call.id, cmd:call.cmd, args:call.args}));
    call.sent = true;
  }
  function invoke(cmd, args = {}) {
    if (['settings_set_widget', 'avatar_resize', 'avatar_open_main'].includes(cmd)) return Promise.reject('No disponible en esta plataforma.');
    if (cmd === 'settings_set_autostart') return Promise.reject('El inicio automático solo está disponible en Windows.');
    if (cmd === 'file_save_as') {
      const link = document.createElement('a');
      link.href = '/api/file/' + encodeURIComponent(args.path) + '?download=1';
      link.download = '';
      link.click();
      return Promise.resolve();
    }
    return new Promise((resolve, reject) => {
      const call = {id:nextId++, cmd, args, resolve, reject, sent:false};
      pending.set(call.id, call);
      if (ready) send(call);
      else call.timer = setTimeout(() => { pending.delete(call.id); reject('Sin conexión'); }, 10000);
    });
  }
  function connect() {
    if (stopped || (socket && (socket.readyState === 0 || socket.readyState === 1))) return;
    clearTimeout(retry);
    dispatch('conn-state', {state:'Conectando'});
    socket = new WebSocket((window.location.protocol === 'https:' ? 'wss://' : 'ws://') + window.location.host + '/api/socket', 'nova.pwa.1');
    socket.binaryType = 'arraybuffer';
    socket.onmessage = message => {
      if (typeof message.data !== 'string') {
        if (typeof window.novaPwa.onAudio === 'function') window.novaPwa.onAudio(message.data);
        return;
      }
      let data;
      try { data = JSON.parse(message.data); } catch (_) { return; }
      if (data.event === 'ready') {
        ready = true;
        attempt = 0;
        for (const call of pending.values()) if (!call.sent) send(call);
        dispatch('conn-state', {state:'Conectado'});
        dispatch('conversation-sync', null);
        dispatch('attention-refresh', null);
        dispatch('nova-pwa-ready', data.payload);
      } else if (data.event) dispatch(data.event, data.payload);
      else if (pending.has(data.id)) {
        const call = pending.get(data.id);
        pending.delete(data.id);
        clearTimeout(call.timer);
        if (Object.prototype.hasOwnProperty.call(data, 'err')) call.reject(data.err);
        else call.resolve(data.ok);
      }
    };
    socket.onclose = event => {
      ready = false;
      socket = null;
      for (const call of pending.values()) { clearTimeout(call.timer); call.reject('Sin conexión'); }
      pending.clear();
      dispatch('conn-state', {state:'Sin conexión', reason:'Sin conexión'});
      if (event.code === 4000 || event.code === 4001) {
        stopped = true;
        if (event.code === 4000) terminal('onReplaced', 'Nova está abierta en otra ventana');
        else terminal('onUnpaired', 'Este dispositivo ya no está emparejado.');
      } else {
        const delay = delays[Math.min(attempt++, delays.length - 1)];
        retry = setTimeout(connect, delay * (0.9 + Math.random() * 0.2));
      }
    };
  }
  function reconnect() { if (!ready && !stopped) connect(); }
  window.addEventListener('online', reconnect);
  window.addEventListener('pageshow', reconnect);
  document.addEventListener('visibilitychange', () => { if (document.visibilityState === 'visible') reconnect(); });
  window.__TAURI__ = {
    core: {invoke, convertFileSrc: id => '/api/file/' + encodeURIComponent(id)},
    event: {
      async listen(name, handler) {
        if (!handlers.has(name)) handlers.set(name, new Set());
        handlers.get(name).add(handler);
        return () => handlers.get(name).delete(handler);
      },
      async emit(name, payload) { dispatch(name, payload); }
    },
    deepLink: {async onOpenUrl() { return () => {}; }, async getCurrent() { return null; }},
    window: {getCurrentWindow() { return {async startDragging() {}}; }}
  };
  connect();
})();
