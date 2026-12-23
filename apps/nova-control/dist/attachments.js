(() => {
const storageKey = 'nova-sent-images';
const messageOpeners = new WeakMap();
function openMessageFile(item, name) { messageOpeners.get(item)?.get(name)?.(); }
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
  const openers = new Map(), companions = new Map(), hidden = new Set();
  for (const record of records) {
    const match = record.name.split(/[/\\]/).pop().match(/^(.*)\.vista-previa(?: \(\d+\))?\.pdf$/i);
    if (!match) continue;
    for (const doc of records) {
      const documentName = doc.name.split(/[/\\]/).pop(), previewName = record.name.split(/[/\\]/).pop();
      const documentMatch = documentName.match(/^(.*)\.(?:docx|xlsx|pptx|odt|ods|odp|doc|xls|ppt)$/i);
      if (documentMatch && documentMatch[1].toLowerCase() === match[1].toLowerCase()) { companions.set(documentName, previewName); hidden.add(record.name); }
    }
  }
  messageOpeners.set(item, openers);
  for (const record of records) {
    const cached = data.slice().reverse().find(x => record.id ? x.id === record.id : !record.remote_path && x.name === record.name);
    const path = record.local_path || record.path || cached?.path, mime = record.mime || imageMime(record.name);
    const kind = window.fileKind(record.name, mime), isImage = kind === 'image';
    let localPath = path, pending = null;
    const row = document.createElement('span'); row.className = 'message-attachment'; row.setAttribute('role','button'); row.tabIndex = 0;
    row.setAttribute('aria-label', `Ver ${record.name}`);
    const visual = isImage && path ? document.createElement('img') : document.createElement('span');
    visual.className = `message-file-icon files-type-${kind}`;
    if (isImage && path) { visual.src = window.__TAURI__.core.convertFileSrc(path); visual.alt = ''; }
    else { visual.textContent = ({image:'IMG',pdf:'PDF',word:'DOC',excel:'XLS',powerpoint:'PPT',other:'ARCH'})[kind]; visual.setAttribute('aria-hidden','true'); }
    const details = document.createElement('span'); details.className = 'message-file-details';
    const name = document.createElement('span'); name.className = 'message-file-name'; name.textContent = record.name;
    const meta = document.createElement('span'); meta.className = 'message-file-meta';
    const size = record.size == null ? '' : record.size < 1024 ? `${record.size} B` : record.size < 1024 * 1024 ? `${Math.round(record.size / 1024)} KB` : `${Math.round(record.size / (1024 * 1024))} MB`;
    meta.textContent = ({image:'Imagen',pdf:'PDF',word:'Word',excel:'Excel',powerpoint:'PowerPoint',other:'Archivo'})[kind] + (size ? ` · ${size}` : '');
    details.append(name, meta);
    const action = document.createElement('span'); action.className = 'message-file-action'; action.textContent = 'Ver';
    row.append(visual, details, action); if (!hidden.has(record.name)) list.append(row);
    function fetchPreview() {
      if (!record.remote_path) return Promise.resolve(null);
      if (!pending) pending = window.__TAURI__.core.invoke('attachment_preview', {path:record.remote_path}).then(result => { localPath = result; row.title = ''; return result; }).catch(() => { row.title = 'Vista previa no disponible en este dispositivo'; return null; });
      return pending;
    }
    function touch(src) { return window.__TAURI__.core.invoke('attachment_preview', {path:src}); }
    function showIcon() {
      const icon = document.createElement('span'); icon.className = visual.className; icon.textContent = 'IMG'; icon.setAttribute('aria-hidden', 'true');
      row.replaceChildren(icon, details, action);
    }
    function imageError(src, retry) {
      localPath = null; row.title = 'Vista previa no disponible en este dispositivo'; showIcon();
      if (retry && record.remote_path) { pending = null; void fetchPreview().then(result => { if (result && result !== src) showImage(result); }); }
    }
    function showImage(src) {
      const image = document.createElement('img'); image.className = visual.className; image.src = window.__TAURI__.core.convertFileSrc(src); image.alt = '';
      image.addEventListener('load', () => { void touch(src).catch(() => {}); });
      image.addEventListener('error', () => imageError(src, false));
      row.replaceChildren(image, details, action);
    }
    if (isImage && path) { visual.addEventListener('load', () => { void touch(path).catch(() => {}); }); visual.addEventListener('error', () => imageError(path, true)); }
    if (isImage && !path && record.remote_path) void fetchPreview().then(result => { if (result) showImage(result); });
    const open = async () => {
      const result = await (localPath ? (record.path && !record.local_path && !record.remote_path ? Promise.resolve(localPath) : touch(localPath).catch(() => { localPath = null; pending = null; return fetchPreview(); })) : fetchPreview());
      if (!result) { row.title = 'Vista previa no disponible en este dispositivo'; return false; }
      try { const view = await Promise.resolve(window.filesView); if (!view?.openViewer) return false; await view.openViewer({name:record.name,path:result,mime}); return true; }
      catch (_) { row.title = 'Vista previa no disponible en este dispositivo'; return false; }
    };
    const basename = record.name.split(/[/\\]/).pop();
    const openRow = async () => {
      const companion = openers.get(companions.get(basename));
      if (companion) {
        if (await companion()) return;
        await open();
        row.title = 'Vista previa no disponible en este dispositivo';
      } else await open();
    };
    if (!openers.has(basename)) openers.set(basename, companions.has(basename) ? openRow : open);
    row.addEventListener('click', openRow); row.addEventListener('keydown', event => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); openRow(); } });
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
window.Attachments = {create, renderMessage, openMessageFile};
})();
