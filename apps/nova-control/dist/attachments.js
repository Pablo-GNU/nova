(() => {
function create({conversation, changed}) {
  const button = document.getElementById('chat-attach');
  const chips = document.getElementById('chat-attachments');
  const status = document.getElementById('chat-attach-status');
  let entries = [], enabled = false, choosing = false;
  function render() {
    chips.replaceChildren();
    for (const entry of entries) {
      const chip = document.createElement('span'); chip.className = 'attachment-chip';
      const name = document.createElement('span'); name.textContent = entry.name;
      const progress = document.createElement('progress'); progress.max = 100; progress.value = entry.progress; progress.setAttribute('aria-label', `Subida de ${entry.name}`);
      const remove = document.createElement('button'); remove.type = 'button'; remove.textContent = '×'; remove.setAttribute('aria-label', `Quitar ${entry.name}`);
      remove.disabled = !enabled;
      remove.addEventListener('click', () => { if (!enabled) return; entries = entries.filter(item => item !== entry); status.textContent = ''; render(); });
      const error = document.createElement('small'); error.className = 'attachment-error'; error.textContent = entry.error || '';
      chip.append(name, progress, remove, error); chips.append(chip);
    }
    button.disabled = !enabled || choosing || entries.length >= 4;
    changed();
  }
  const listening = window.__TAURI__.event.listen('file-progress', event => {
    const value = event.payload || {};
    const entry = entries.find(item => item.uploadId === value.upload_id);
    if (!entry || entry.id || entry.error) return;
    entry.progress = value.total > 0 ? Math.max(0, Math.min(100, value.sent / value.total * 100)) : 0;
    render();
  });
  async function upload(entry, conversationId) {
    try {
      entry.id = await window.__TAURI__.core.invoke('file_send', {path:entry.path, toKind:'core', toId:null, destPath:null, conversation:conversationId, uploadId:entry.uploadId});
      entry.progress = 100;
    } catch (error) {
      const detail = String(error);
      entry.error = /at most 100 MiB|supera 100 MB/i.test(detail) ? 'El archivo supera 100 MB' : `No se pudo subir: ${detail}`;
    }
    render();
  }
  button.addEventListener('click', async () => {
    if (!enabled || choosing || entries.length >= 4) return;
    choosing = true; render();
    try {
      await listening;
      const selected = await window.__TAURI__.dialog.open({multiple:true});
      const paths = selected == null ? [] : Array.isArray(selected) ? selected : [selected];
      const available = 4 - entries.length;
      status.textContent = paths.length > available ? 'Puedes adjuntar hasta 4 archivos.' : '';
      const conversationId = conversation();
      for (const path of paths.slice(0, available)) {
        const entry = {path, name:path.split(/[\\/]/).pop(), uploadId:window.crypto.randomUUID(), progress:0, id:null, error:''};
        entries.push(entry); render(); void upload(entry, conversationId);
      }
    } catch (error) { status.textContent = `No se pudo abrir el selector: ${String(error)}`; }
    finally { choosing = false; render(); }
  });
  return {
    setEnabled(value) { enabled = value; button.disabled = !enabled || choosing || entries.length >= 4; for (const chip of chips.children) chip.children[2].disabled = !enabled; },
    ready: () => !choosing && entries.every(entry => entry.id && !entry.error),
    hasItems: () => choosing || entries.length > 0,
    items: () => entries.map(entry => ({id:entry.id, name:entry.name})),
    clear() { entries = []; status.textContent = ''; render(); },
  };
}
window.Attachments = {create};
})();
