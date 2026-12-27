export function createRestart({ api, render, expire = () => {}, csrf = () => null,
  setTimer = setTimeout, clearTimer = clearTimeout }) {
  let state = 'idle', running = [], busy = false, generation = 0, wait;
  function show(next, message) { state = next; render({ state, running, message }); }
  function error() { show('error', { title: 'No puedo hablar con Nova.',
    detail: 'Comprueba la conexión.' }); }
  function responseError(result) {
    if (result.status === 503 && result.data?.error === 'unsupported') {
      return show('error', { title: 'No puedo reiniciarme desde aquí.',
        detail: 'Nova no está funcionando como servicio en este servidor.' });
    }
    if (result.status === 409 && result.data?.error === 'busy') {
      return show('error', { title: 'Ahora no puedo reiniciarme.',
        detail: 'Hay una actualización o un reinicio en marcha.' });
    }
    show('error', { title: 'No he podido reiniciarme.', detail: 'Vuelve a intentarlo.' });
  }
  function cancelWait() {
    if (!wait) return;
    clearTimer(wait.timer);
    clearTimer(wait.deadline);
    wait = null;
  }
  function beginWait(instance) {
    cancelWait();
    const current = { instance, disrupted: false };
    wait = current;
    show('waiting', { title: 'Vuelvo enseguida…', detail: '', thinking: true });
    current.deadline = setTimer(() => {
      if (wait !== current) return;
      cancelWait();
      show('unconfirmed', { title: 'No he podido confirmar el reinicio.',
        detail: 'No he podido confirmar el reinicio. Mira el servidor.' });
    }, 120000);
    async function poll() {
      let result;
      try {
        result = await api.session();
      } catch {
        if (wait !== current) return;
        current.disrupted = true;
      }
      if (wait !== current) return;
      if (result?.status === 401) {
        const message = current.disrupted ? 'Ya estoy de vuelta. Entra otra vez.' : undefined;
        cancelWait();
        state = 'done';
        expire(message);
        return;
      }
      if ([502, 503, 504].includes(result?.status)) current.disrupted = true;
      if (result?.status === 200) {
        const next = result.data?.instance;
        const known = typeof current.instance === 'string' && current.instance &&
          typeof next === 'string' && next;
        if (known ? next !== current.instance : current.disrupted) {
          cancelWait();
          show('done', { title: 'Ya estoy aquí.', detail: 'Todo listo.' });
          return;
        }
      }
      current.timer = setTimer(poll, 2000);
    }
    current.timer = setTimer(poll, 2000);
  }
  let previousInstance;
  return {
    async start() {
      if (busy) return;
      busy = true;
      const current = generation;
      try {
        const result = await api.restartStatus();
        if (current !== generation) return;
        if (result.status === 401) return expire();
        if (result.status !== 200 || !Array.isArray(result.data?.running)) {
          return responseError(result);
        }
        running = result.data.running;
        show('confirm', { title: '¿Me reinicio?', detail: 'Esto interrumpirá lo que esté haciendo.' });
      } catch { if (current === generation) error(); }
      finally { if (current === generation) busy = false; }
    },
    async confirm() {
      if (busy || state !== 'confirm') return;
      busy = true;
      const current = generation;
      try {
        let session;
        try { session = await api.session(); } catch { session = null; }
        if (current !== generation) return;
        if (session?.status === 401) return expire();
        previousInstance = session?.status === 200 ? session.data?.instance : undefined;
        const result = await api.restart(csrf());
        if (current !== generation) return;
        if (result.status === 401) return expire();
        if (result.status !== 202) return responseError(result);
        beginWait(previousInstance);
      } catch { if (current === generation) error(); }
      finally { if (current === generation) busy = false; }
    },
    checkAgain() { if (state === 'unconfirmed') beginWait(previousInstance); },
    stop() {
      generation++;
      cancelWait();
      busy = false;
      state = 'idle';
    }
  };
}
