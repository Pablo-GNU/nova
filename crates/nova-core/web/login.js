export function createLogin({ api, render, clearPassword, focusPassword, now = Date.now,
  setTimer = setInterval, clearTimer = clearInterval }) {
  let state = 'entry';
  let csrf = null;
  let timer;
  let deadline = 0;
  const show = (next, extra = {}) => { state = next; render({ state, ...extra }); };
  const offline = () => show('offline', {
    message: 'No puedo hablar con Nova. Comprueba que estás en casa y vuelve a intentarlo.'
  });
  const session = data => { csrf = data.csrf; show('signed-in', { user: data.user }); };
  function wait(seconds) {
    deadline = now() + Math.max(0, Number(seconds) || 0) * 1000;
    function update() {
      const remaining = Math.ceil((deadline - now()) / 1000);
      if (remaining <= 0) {
        clearTimer(timer);
        show('entry');
      } else {
        show('wait', { message: `Espera ${remaining} ${remaining === 1 ? 'segundo' : 'segundos'} antes de volver a intentarlo.` });
      }
    }
    update();
    if (state === 'wait') timer = setTimer(update, 1000);
  }
  return {
    async start() {
      try {
        const result = await api.session();
        if (result.status === 200) session(result.data);
        else if (result.status === 401) show('entry');
        else if (result.status === 503) show('unconfigured');
        else offline();
      } catch { offline(); }
    },
    async submit(user, password) {
      if (state === 'sending' || state === 'wait') return;
      show('sending');
      try {
        const result = await api.login(user, password);
        if (result.status === 200) session(result.data);
        else if (result.status === 401) {
          show('rejected', {
            message: 'No se pudo entrar. Comprueba tus datos e inténtalo de nuevo.'
          });
          focusPassword();
        } else if (result.status === 429) wait(result.data?.seconds);
        else if (result.status === 503) show('unconfigured');
        else offline();
      } catch { offline(); }
      finally { clearPassword(); }
    },
    getCsrf() { return csrf; },
    expire(message) { csrf = null; show('entry', { message }); },
    async logout() {
      if (!csrf) return;
      try {
        const result = await api.logout(csrf);
        if (result.status !== 200 && result.status !== 204) return offline();
        csrf = null;
        show('entry');
      } catch { offline(); }
    }
  };
}
