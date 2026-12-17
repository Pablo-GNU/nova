(() => {
function create({invoke}) {
  const el = id => document.getElementById(`settings-${id}`);
  const openButton = el('open'), dialog = el('dialog'), closeButton = el('close');
  const widget = el('widget'), autostart = el('autostart'), status = el('status');
  const autostartError = document.createElement('span');
  autostartError.id = 'settings-autostart-error';
  autostartError.setAttribute('role', 'status');
  autostart.insertAdjacentElement('afterend', autostartError);
  let busy = false, returnFocus = null, widgetValue = false, autostartValue = false;
  let widgetReady = false, autostartReady = false;
  function update() { widget.disabled = busy || !widgetReady; autostart.disabled = busy || !autostartReady; }
  function errorMessage(error) { status.textContent = String(error); status.dataset.state = 'error'; }
  function clearError() { status.textContent = ''; status.dataset.state = ''; }
  async function open() {
    if (!dialog.hidden || busy) return;
    returnFocus = document.activeElement || openButton;
    dialog.hidden = false; closeButton.focus(); widgetReady = autostartReady = false; busy = true; update(); clearError();
    autostartError.textContent = '';
    try {
      const value = await invoke('settings_get');
      widget.checked = widgetValue = value.widget; widgetReady = true;
      if (value.autostart.error) autostartError.textContent = value.autostart.error;
      else {
        autostart.checked = autostartValue = value.autostart.state === 'enabled';
        autostartReady = true;
        if (value.autostart.state === 'mismatch') autostartError.textContent = 'Apunta a otra copia de Nova';
      }
    } catch (error) { errorMessage(error); }
    finally { busy = false; update(); }
  }
  function close() {
    if (busy) return;
    dialog.hidden = true;
    if (returnFocus && returnFocus.focus) returnFocus.focus();
  }
  async function change(control, name) {
    if (busy || (name === 'widget' ? !widgetReady : !autostartReady)) return;
    const enabled = control.checked, focused = document.activeElement === control;
    busy = true; update(); clearError();
    try {
      if (name === 'widget') { await invoke('settings_set_widget', {enabled}); widgetValue = enabled; }
      else { await invoke('settings_set_autostart', {enabled}); autostartValue = enabled; autostartError.textContent = ''; }
    } catch (error) {
      control.checked = name === 'widget' ? widgetValue : autostartValue;
      errorMessage(error);
    } finally { busy = false; update(); if (focused && !dialog.hidden) control.focus(); }
  }
  openButton.addEventListener('click', open);
  closeButton.addEventListener('click', close);
  widget.addEventListener('change', () => change(widget, 'widget'));
  autostart.addEventListener('change', () => change(autostart, 'autostart'));
  document.addEventListener('keydown', event => {
    if (dialog.hidden) return;
    if (event.key === 'Escape') { event.preventDefault(); close(); return; }
    if (event.key !== 'Tab') return;
    const focusable = [closeButton, widget, autostart].filter(item => !item.disabled && !item.hidden);
    const pos = focusable.indexOf(document.activeElement);
    if (event.shiftKey && pos <= 0) { event.preventDefault(); focusable[focusable.length - 1].focus(); }
    else if (!event.shiftKey && (pos < 0 || pos === focusable.length - 1)) { event.preventDefault(); focusable[0].focus(); }
  });
  return {open, widgetChanged(enabled) { widget.checked = widgetValue = enabled; }};
}
window.Settings = {create};
})();
