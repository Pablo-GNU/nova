(() => {
const storageKey = 'nova-sent-images';
const imageMime = name => ({png:'image/png',jpg:'image/jpeg',jpeg:'image/jpeg',gif:'image/gif',webp:'image/webp'})[(name.split('.').pop() || '').toLowerCase()];
function saved() {
  try { const data = JSON.parse(window.localStorage.getItem(storageKey) || '[]'); return Array.isArray(data) ? data.filter(x => x && typeof x.name === 'string' && typeof x.path === 'string').slice(-200) : []; } catch (_) { return []; }
}
function remember(id, name, path, size, conversation, date) {
  if (!path || !imageMime(name)) return;
  try { const data = saved().filter(x => x.id !== id); data.push({id,name,path,size,conversation,date}); window.localStorage.setItem(storageKey, JSON.stringify(data.slice(-200))); } catch (_) { /* storage is optional */ }
}
function renderMessage(item, text, attachments = []) {
  const data = saved(), list = document.createElement('span'); list.className = 'message-attachments';
  const records = attachments.map(value => typeof value === 'string' ? {name:value} : value).filter(value => value && value.name);
  const lines = String(text).match(/\[Adjuntos: [^\]\r\n]*\]/g) || [];
  for (const line of lines) {
    const content = line.slice(11, -1);
    for (const match of content.matchAll(/(?:^|, )(.+?) \(([^,()]+), (\d+)\)(?=, |$)/g)) {
      const name = match[1].split(/[/\\]/).pop();
      const parsed = {name, remote_path:match[1], mime:match[2], size:Number(match[3])};
      const index = records.findIndex(record => record.name === name);
      if (index < 0) records.push(parsed);
      else records[index] = {...parsed, ...records[index]};
    }
  }
  const cleanText = lines.length ? String(text).replace(/\[Adjuntos: [^\]\r\n]*\]/g, '').replace(/(?:\r?\n[ \t]*)+$/, '') : String(text);
  if (!records.length) {
    for (const entry of data.slice().reverse()) {
      const escaped = entry.name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      if (!records.some(x => x.name === entry.name) && lines.some(line => new RegExp('(?:^|[/\\\\\\s,:])' + escaped + '(?=\\s*(?:\\(|,|\\]))').test(line))) records.push({id:entry.id,name:entry.name,path:entry.path});
    }
  }
  for (const record of records) {
    const cached = data.slice().reverse().find(x => record.id ? x.id === record.id : !record.remote_path && x.name === record.name);
    const path = record.local_path || record.path || cached?.path, mime = record.mime || imageMime(record.name);
    const isImage = mime && mime.startsWith('image/');
    let chip;
    if (record.size !== undefined) {
      chip = document.createElement('span'); chip.className = 'message-attachment';
      const size = record.size < 1024 ? `${record.size} B` : record.size < 1024 * 1024 ? `${Math.round(record.size / 1024)} KB` : `${Math.round(record.size / (1024 * 1024))} MB`;
      chip.textContent = `${record.name} · ${size}`;
    }
    function thumbnail(localPath, fallback) {
      const button = document.createElement('button'); button.type = 'button'; button.className = 'message-thumbnail'; button.setAttribute('aria-label', `Ver ${record.name}`);
      const image = document.createElement('img'); image.src = window.__TAURI__.core.convertFileSrc(localPath); image.alt = record.name;
      let available = true;
      image.addEventListener('error', () => { available = false; button.replaceChildren(); button.textContent = record.name; button.className = 'message-attachment'; button.disabled = true; if (fallback) fallback(); });
      button.addEventListener('click', () => { if (available) Promise.resolve(window.filesView).then(view => view?.openViewer({name:record.name,path:localPath,mime})); });
      button.append(image);
      return button;
    }
    function fetchPreview() {
      if (!record.remote_path) return;
      void window.__TAURI__.core.invoke('attachment_preview', {path:record.remote_path}).then(localPath => {
        if (icon) icon.hidden = true; if (chip) chip.title = ''; (chip || list).append(thumbnail(localPath));
      }).catch(() => { if (chip) chip.title = 'Vista previa no disponible en este dispositivo'; });
    }
    let icon;
    if (path && isImage) {
      const button = thumbnail(path, record.remote_path ? fetchPreview : null);
      if (chip) { chip.append(button); list.append(chip); } else list.append(button);
    } else {
      if (!chip) { chip = document.createElement('span'); chip.className = 'message-attachment'; chip.textContent = record.name; }
      if (isImage) { icon = document.createElement('span'); icon.className = 'message-attachment-icon'; icon.setAttribute('aria-hidden', 'true'); chip.append(icon); chip.title = 'Vista previa no disponible en este dispositivo'; }
      else if (path) {
        icon = document.createElement('span'); icon.className = 'message-file-icon'; icon.setAttribute('aria-hidden', 'true');
        const ext = (record.name.split('.').pop() || '').toLowerCase();
        icon.textContent = ext === 'pdf' ? 'PDF' : ['doc','docx','odt','rtf'].includes(ext) ? 'W' : ['xls','xlsx','ods'].includes(ext) ? 'X' : ['ppt','pptx','odp'].includes(ext) ? 'P' : 'FILE';
        chip.append(icon); chip.setAttribute('role','button'); chip.tabIndex=0;
        const open = () => Promise.resolve(window.filesView).then(view => view?.openViewer({name:record.name,path,mime}));
        chip.addEventListener('click',open); chip.addEventListener('keydown',event=>{ if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); open(); } });
      }
      list.append(chip);
      if (isImage) fetchPreview();
    }
  }
  if (records.length) item.append(list);
  return cleanText;
}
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
      const result = await window.__TAURI__.core.invoke('file_send', {token:entry.token, toKind:'core', toId:null, destPath:null, conversation:conversationId, uploadId:entry.uploadId});
      entry.id = typeof result === 'string' ? result : result.transfer_id;
      entry.local_path = typeof result === 'object' && result ? result.local_path : null;
      const date = Math.floor(Date.now() / 1000);
      remember(entry.id, entry.name, entry.local_path, entry.size, conversationId, date);
      if (window.filesView) Promise.resolve(window.filesView).then(view => view?.recordOutgoing?.({transfer_id:entry.id,name:entry.name,local_path:entry.local_path,size:entry.size,conversation:conversationId,created_at:date,to:{kind:'core'},state:'delivered'})).catch(() => {});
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
      const selected = await window.__TAURI__.core.invoke('files_pick');
      const available = 4 - entries.length;
      status.textContent = selected.length > available ? 'Puedes adjuntar hasta 4 archivos.' : '';
      const conversationId = conversation();
      for (const file of selected.slice(0, available)) {
        const entry = {token:file.token, name:file.name, size:file.size, uploadId:window.crypto.randomUUID(), progress:0, id:null, error:''};
        entries.push(entry); render(); void upload(entry, conversationId);
      }
    } catch (error) { status.textContent = `No se pudo abrir el selector: ${String(error)}`; }
    finally { choosing = false; render(); }
  });
  return {
    setEnabled(value) { enabled = value; button.disabled = !enabled || choosing || entries.length >= 4; for (const chip of chips.children) chip.children[2].disabled = !enabled; },
    ready: () => !choosing && entries.every(entry => entry.id && !entry.error),
    hasItems: () => choosing || entries.length > 0,
    items: () => entries.map(entry => ({id:entry.id, name:entry.name, local_path:entry.local_path || null})),
    clear() { entries = []; status.textContent = ''; render(); },
  };
}
window.Attachments = {create, renderMessage};
})();
