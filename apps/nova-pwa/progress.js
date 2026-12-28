(function () {
  'use strict';
  const form = document.getElementById('chat-form');
  if (!form || !form.parentNode) return;
  let panel, label, bar, fill, timer;
  function remove() { if (panel) panel.remove(); panel = label = bar = fill = null; }
  window.__TAURI__.event.listen('file-upload-progress', ({payload: p}) => {
    if (!p) return;
    clearTimeout(timer);
    if (p.state === 'done') { remove(); return; }
    if (!panel) {
      panel = document.createElement('div'); panel.className = 'nova-upload';
      label = document.createElement('div');
      bar = document.createElement('div'); bar.className = 'nova-upload-bar';
      bar.setAttribute('role', 'progressbar'); bar.setAttribute('aria-valuemin', '0'); bar.setAttribute('aria-valuemax', '100');
      fill = document.createElement('div'); fill.className = 'nova-upload-fill'; bar.append(fill);
      panel.append(label, bar); form.parentNode.insertBefore(panel, form);
    }
    if (p.state === 'failed') {
      label.textContent = `No se pudo subir ${p.name}.`; bar.hidden = true;
      timer = setTimeout(remove, 5000); return;
    }
    const percent = p.total > 0 ? Math.max(0, Math.min(100, Math.floor(p.sent * 100 / p.total))) : 0;
    bar.hidden = false; label.textContent = `${p.name} · ${percent}%`;
    bar.setAttribute('aria-label', `Subida de ${p.name}`); bar.setAttribute('aria-valuenow', String(percent));
    fill.style.width = percent + '%';
  });
})();
