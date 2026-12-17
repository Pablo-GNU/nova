(() => {
function create({invoke}) {
  const el = id => document.getElementById(`settings-${id}`);
  const openButton = el('open'), dialog = el('dialog'), closeButton = el('close');
  const widget = el('widget'), autostart = el('autostart'), status = el('status');
  let busy = false, returnFocus = null, widgetValue = false, autostartValue = false, ready = false;
  function update() { widget.disabled = busy || !ready; autostart.disabled = busy || !ready; }
  function errorMessage(error) {
    status.textContent = String(error); status.dataset.state = 'error';
  }
  function clearError() { status.textContent = ''; status.dataset.state = ''; }
  async function open() {
    if (!dialog.hidden || busy) return;
    returnFocus = document.activeElement || openButton;
    dialog.hidden = false; closeButton.focus(); ready = false; busy = true; update(); clearError();
    try {
      const value = await invoke('settings_get');
      widget.checked = widgetValue = value.widget;
      autostart.checked = autostartValue = value.autostart;
      ready = true;
    } catch (error) { errorMessage(error); }
    finally { busy = false; update(); }
  }
  function close() {
    if (busy) return;
    dialog.hidden = true;
    if (returnFocus && returnFocus.focus) returnFocus.focus();
  }
  async function change(control, name) {
    if (busy || !ready) return;
    const enabled = control.checked;
    busy = true; update(); clearError();
    try {
      if (name === 'widget') { await invoke('settings_set_widget', {enabled}); widgetValue = enabled; }
      else { await invoke('settings_set_autostart', {enabled}); autostartValue = enabled; }
    } catch (error) {
      control.checked = name === 'widget' ? widgetValue : autostartValue;
      errorMessage(error);
    } finally { busy = false; update(); }
  }
  openButton.addEventListener('click', open);
  closeButton.addEventListener('click', close);
  widget.addEventListener('change', () => change(widget, 'widget'));
  autostart.addEventListener('change', () => change(autostart, 'autostart'));
  dialog.addEventListener('keydown', event => {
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
