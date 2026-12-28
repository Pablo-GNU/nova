/* Browser transport for the control pages. */
(function () {
  'use strict';
  const handlers = new Map(), pending = new Map();
  let socket, ready = false, nextId = 1, retry, attempt = 0, stopped = false, checking = false, checkedSession = false, wasReady = false;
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
  function failPending() {
    for (const call of pending.values()) { clearTimeout(call.timer); call.reject('Sin conexión'); }
    pending.clear();
  }
  function send(call) {
    clearTimeout(call.timer);
    call.timer = null;
    socket.send(JSON.stringify({id:call.id, cmd:call.cmd, args:call.args}));
    call.sent = true;
  }
  function pickFiles() {
    return new Promise((resolve, reject) => {
      const input = document.createElement('input');
      input.type = 'file'; input.multiple = true; input.style.display = 'none';
      if (document.body) document.body.appendChild(input);
      let settled = false, focusTimer;
      function cleanup() {
        clearTimeout(focusTimer);
        if (window.removeEventListener) window.removeEventListener('focus', onFocus);
        if (input.remove) input.remove();
      }
      function finish(value) { if (!settled) { settled = true; cleanup(); resolve(value); } }
      function onFocus() { focusTimer = setTimeout(() => { if (!input.files || !input.files.length) finish([]); }, 1000); }
      window.addEventListener('focus', onFocus);
      input.addEventListener('cancel', () => finish([]));
      input.addEventListener('change', async () => {
        if (settled) return;
        settled = true; cleanup();
        try {
          const result = [];
          for (const file of input.files || []) {
            const {token} = await invoke('begin_upload', {name:file.name, size:file.size});
            for (let offset = 0; offset < file.size; offset += 262144) {
              const bytes = new Uint8Array(await file.slice(offset, offset + 262144).arrayBuffer());
              let binary = '';
              for (const byte of bytes) binary += String.fromCharCode(byte);
              await invoke('append_upload', {token, offset, data:btoa(binary)});
              dispatch('file-upload-progress', {name:file.name, sent:offset + bytes.length, total:file.size});
            }
            const uploaded = await invoke('finish_upload', {token});
            result.push({token:uploaded.token, name:uploaded.name, size:uploaded.size});
          }
          resolve(result);
        } catch (error) { reject(String(error)); }
      });
      input.click();
    });
  }
  const local = {
    voice_devices: () => ({inputs:['Predeterminado'], outputs:['Predeterminado'], input:null, output:null, input_error:null, output_error:null, missing_notice:'No se encontró el dispositivo seleccionado; uso el predeterminado.'}),
    settings_set_voice_input: () => null,
    settings_set_voice_output: () => null,
    settings_set_widget: () => null,
    settings_set_autostart: () => null,
    settings_set_core_alternative: () => null,
    avatar_resize: () => null,
    avatar_open_main: () => null,
    voice_test_tone: () => window.novaPwa.testTone ? window.novaPwa.testTone() : Promise.reject('No disponible todavía'),
    voice_test_microphone: () => window.novaPwa.testMicrophone ? window.novaPwa.testMicrophone() : Promise.reject('No disponible todavía'),
    files_pick: pickFiles,
    file_save_as: ({path}) => {
      const link = document.createElement('a');
      link.href = '/api/file/' + encodeURIComponent(path) + '?download=1';
      link.download = '';
      link.click();
      return null;
    }
  };
  function invoke(cmd, args = {}) {
    if (Object.prototype.hasOwnProperty.call(local, cmd)) {
      try { return Promise.resolve(local[cmd](args)); } catch (error) { return Promise.reject(error); }
    }
    return new Promise((resolve, reject) => {
      const call = {id:nextId++, cmd, args, resolve, reject, sent:false};
      pending.set(call.id, call);
      if (ready) send(call);
      else call.timer = setTimeout(() => { pending.delete(call.id); reject('Sin conexión'); }, 10000);
    });
  }
  async function connect() {
    if (stopped || checking || socket) return;
    clearTimeout(retry);
    dispatch('conn-state', {state:'Conectando'});
    if (!checkedSession) {
      checking = true;
      try {
        const response = await fetch('/api/session', {credentials:'same-origin', cache:'no-store'});
        if (!response.ok) throw new Error('Sin conexión');
        const session = await response.json();
        if (!session.paired) { stopped = true; terminal('onUnpaired', 'Este dispositivo ya no está emparejado.'); return; }
        checkedSession = true;
      } catch (_) {
        failPending();
        dispatch('conn-state', {state:'Sin conexión', reason:'Sin conexión'});
        const delay = delays[Math.min(attempt++, delays.length - 1)];
        retry = setTimeout(connect, delay * (0.8 + Math.random() * 0.4));
        return;
      } finally { checking = false; }
    }
    if (stopped || socket) return;
    socket = new WebSocket((window.location.protocol === 'https:' ? 'wss://' : 'ws://') + window.location.host + '/api/socket', 'nova.pwa.1');
    const current = socket;
    let receivedReady = false;
    socket.binaryType = 'arraybuffer';
    socket.onmessage = message => {
      if (socket !== current) return;
      if (typeof message.data !== 'string') {
        if (typeof window.novaPwa.onAudio === 'function') window.novaPwa.onAudio(message.data);
        return;
      }
      let data;
      try { data = JSON.parse(message.data); } catch (_) { return; }
      if (data.event === 'ready') {
        receivedReady = true;
        ready = true;
        attempt = 0;
        for (const call of pending.values()) if (!call.sent) send(call);
        if (wasReady) {
          dispatch('conn-state', {state:'Conectado'});
          dispatch('attention-refresh', {});
          dispatch('conversation-sync', null);
        }
        wasReady = true;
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
      if (socket !== current) return;
      ready = false;
      socket = null;
      if (!receivedReady) checkedSession = false;
      failPending();
      dispatch('conn-state', {state:'Sin conexión', reason:'Sin conexión'});
      if (event.code === 4000 || event.code === 4001) {
        stopped = true;
        if (event.code === 4000) terminal('onReplaced', 'Nova está abierta en otra ventana');
        else terminal('onUnpaired', 'Este dispositivo ya no está emparejado.');
      } else {
        const delay = delays[Math.min(attempt++, delays.length - 1)];
        retry = setTimeout(connect, delay * (0.8 + Math.random() * 0.4));
      }
    };
  }
  function reconnect() { if (!ready && !stopped) connect(); }
  window.addEventListener('online', reconnect);
  window.addEventListener('pageshow', reconnect);
  let hiddenAt = document.visibilityState === 'hidden' ? Date.now() : null;
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState !== 'visible') { hiddenAt = Date.now(); return; }
    const stale = hiddenAt !== null && Date.now() - hiddenAt > 20000;
    hiddenAt = null;
    if (stale && socket) {
      const old = socket;
      socket = null; ready = false;
      failPending();
      dispatch('conn-state', {state:'Sin conexión', reason:'Sin conexión'});
      old.close();
    }
    reconnect();
  });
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
    opener: {openPath: id => window.open('/api/file/' + encodeURIComponent(id), '_blank', 'noopener')},
    deepLink: {async onOpenUrl() { return () => {}; }, async getCurrent() { return null; }},
    window: {getCurrentWindow() { return {async startDragging() {}}; }}
  };
  connect();
})();
