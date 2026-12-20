(() => {
function classify(text) {
  const value = text.trim().toLowerCase().normalize('NFD').replace(/[\u0300-\u036f]/g, '').replace(/^[¡¿]+|[.!¡¿?]+$/g, '').trim();
  if (value === '/new') return 'new';
  if (/^(?:(?:quiero|quisiera|deseo)(?:\s+(?:iniciar|empezar|crear|abrir))?|(?:puedes|podes|podrias)\s+(?:iniciar|empezar|crear|abrir)|inicia|iniciar|empezar|empeza|crea|crear)\s+(?:una\s+)?(?:nueva\s+conversacion|conversacion\s+nueva)$/.test(value)) return 'new';
  if (/^(?:(?:quiero|quisiera|deseo|puedes|podes|podrias)\s+retomar|retomar|retoma)\s+otra$/.test(value)) return 'list';
  if (/^(?:(?:quiero|quisiera|deseo|puedes|podes|podrias)\s+(?:retomar|ver|mostrar|abrir)|retomar|retoma|mostrar|muestra|ver)\s+(?:otra\s+conversacion|conversaciones|mis\s+conversaciones|(?:la\s+)?lista\s+de\s+conversaciones)$/.test(value)) return 'list';
  return null;
}
function errorMessage(error) {
  const detail = String(error);
  const match = /core error ["']([^"']+)["']/i.exec(detail);
  const code = match ? match[1] : detail === 'offline' ? 'offline' : detail === 'request timed out' ? 'timeout' : '';
  if (code === 'unsupported') return {message: 'El núcleo de Nova necesita actualizarse para gestionar conversaciones.'};
  if (code === 'offline') return {message: 'Nova no está conectado ahora mismo.'};
  if (code === 'busy' || code === 'timeout') return {message: 'Nova está ocupado o tardó demasiado. Inténtalo de nuevo.'};
  return {message: 'No se pudo completar la operación.', code};
}
function create({invoke, canChange, mutate}) {
  const el = id => document.getElementById('conversation-' + id);
  const openButton = el('open'), newButton = el('new'), dialog = el('dialog'), closeButton = el('close');
  const status = el('status'), items = el('items'), prev = el('prev'), next = el('next'), page = el('page');
  let busy = false, cursors = [null], index = 0, nextCursor = null, returnFocus = null, currentId = null;
  function caption(text) { status.textContent = text; status.title = ''; status.dataset.state = text ? 'caption' : ''; }
  function showError(error) {
    const result = errorMessage(error);
    caption(result.message); status.dataset.state = 'error'; status.title = String(error);
    if (result.code) { const code = document.createElement('small'); code.className = 'conversation-error-code'; code.textContent = `Código: ${result.code}`; status.append(code); }
  }
  function setCurrentId(id) {
    currentId = typeof id === 'string' ? id : null;
    for (const item of items.children) {
      const existing = item.children[2];
      if (existing) { if (existing.remove) existing.remove(); else item.children.splice(2, 1); }
      if (item.removeAttribute) item.removeAttribute('aria-current');
      if (item.conversationId === currentId) {
        const badge = document.createElement('small'); badge.className = 'conversation-current'; badge.textContent = 'Actual'; item.append(badge); item.setAttribute('aria-current', 'true');
      }
    }
  }
  function update() {
    openButton.disabled = busy || !canChange(); newButton.disabled = busy || !canChange();
    prev.disabled = busy || index === 0; next.disabled = busy || nextCursor == null;
    for (const item of items.children) item.disabled = busy || !canChange();
  }
  function close() {
    if (busy) return;
    dialog.hidden = true;
    if (returnFocus && returnFocus.focus) returnFocus.focus();
  }
  async function load(target) {
    if (busy) return;
    const focused = document.activeElement;
    busy = true; update();
    if (focused && focused.disabled) closeButton.focus();
    caption('Cargando conversaciones…');
    try {
      const result = await invoke('conversation_list', {cursor: cursors[target]});
      index = target; nextCursor = result.next_cursor;
      items.replaceChildren();
      for (const item of result.items) {
        const button = document.createElement('button'); button.type = 'button'; button.className = 'conversation-item'; button.conversationId = item.id;
        const title = document.createElement('span'); title.textContent = item.title || 'Conversación sin título';
        const date = document.createElement('small');
        const d = new Date(item.updated_at * 1000);
        date.textContent = Number.isFinite(d.getTime()) ? d.toLocaleString('es') : 'Fecha desconocida';
        button.append(title, date);
        if (item.id === currentId) { const badge = document.createElement('small'); badge.className = 'conversation-current'; badge.textContent = 'Actual'; button.append(badge); button.setAttribute('aria-current', 'true'); }
        button.addEventListener('click', () => change('conversation_switch', {id:item.id}));
        items.append(button);
      }
      caption(result.items.length ? '' : 'No hay conversaciones en esta página.');
      page.textContent = `Página ${index + 1}`;
    } catch (error) { showError(error); }
    finally {
      busy = false; update();
      if (focused && focused !== closeButton && focused.focus) (focused.disabled ? closeButton : focused).focus();
    }
  }
  async function open() {
    if (busy || !canChange()) return;
    returnFocus = document.activeElement || openButton; dialog.hidden = false; closeButton.focus();
    cursors = [null]; index = 0; nextCursor = null; items.replaceChildren();
    await load(0);
  }
  async function change(name, args) {
    if (busy || !canChange()) return;
    if (dialog.hidden) returnFocus = document.activeElement || newButton;
    busy = true; update();
    if (!dialog.hidden) closeButton.focus();
    caption(name === 'conversation_new' ? 'Creando conversación…' : 'Abriendo conversación…');
    try {
      const result = await mutate(name, args);
      setCurrentId(result?.id ?? (name === 'conversation_switch' ? args.id : null));
      caption('');
      busy = false; update(); close();
    } catch (error) {
      showError(error);
      if (dialog.hidden) { returnFocus = document.activeElement; dialog.hidden = false; closeButton.focus(); }
    } finally { busy = false; update(); }
  }
  openButton.addEventListener('click', open); newButton.addEventListener('click', () => change('conversation_new'));
  closeButton.addEventListener('click', close);
  prev.addEventListener('click', () => load(index - 1));
  next.addEventListener('click', () => { if (nextCursor != null) { cursors[index + 1] = nextCursor; return load(index + 1); } });
  dialog.addEventListener('keydown', event => {
    if (event.key === 'Escape') { event.preventDefault(); close(); }
    if (event.key !== 'Tab') return;
    const focusable = [closeButton, ...items.children, prev, next].filter(item => !item.disabled && !item.hidden);
    const pos = focusable.indexOf(document.activeElement);
    if (!focusable.length) return;
    if (event.shiftKey && pos <= 0) { event.preventDefault(); focusable[focusable.length - 1].focus(); }
    else if (!event.shiftKey && (pos < 0 || pos === focusable.length - 1)) { event.preventDefault(); focusable[0].focus(); }
  });
  update();
  return {open, newConversation: () => change('conversation_new'), update, setCurrentId};
}
window.Conversations = {classify, create, errorMessage};
})();
