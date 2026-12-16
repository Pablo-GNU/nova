const glyphs={A:['01110','10001','10001','11111','10001','10001','10001'],B:['11110','10001','10001','11110','10001','10001','11110'],C:['01111','10000','10000','10000','10000','10000','01111'],D:['11110','10001','10001','10001','10001','10001','11110'],E:['11111','10000','10000','11110','10000','10000','11111'],F:['11111','10000','10000','11110','10000','10000','10000'],G:['01111','10000','10000','10111','10001','10001','01111'],H:['10001','10001','10001','11111','10001','10001','10001'],I:['11111','00100','00100','00100','00100','00100','11111'],J:['00111','00010','00010','00010','10010','10010','01100'],K:['10001','10010','10100','11000','10100','10010','10001'],L:['10000','10000','10000','10000','10000','10000','11111'],M:['10001','11011','10101','10101','10001','10001','10001'],N:['10001','11001','10101','10011','10001','10001','10001'],O:['01110','10001','10001','10001','10001','10001','01110'],P:['11110','10001','10001','11110','10000','10000','10000'],Q:['01110','10001','10001','10001','10101','10010','01101'],R:['11110','10001','10001','11110','10100','10010','10001'],S:['01111','10000','10000','01110','00001','00001','11110'],T:['11111','00100','00100','00100','00100','00100','00100'],U:['10001','10001','10001','10001','10001','10001','01110'],V:['10001','10001','10001','10001','10001','01010','00100'],W:['10001','10001','10001','10101','10101','10101','01010'],X:['10001','10001','01010','00100','01010','10001','10001'],Y:['10001','10001','01010','00100','00100','00100','00100'],Z:['11111','00001','00010','00100','01000','10000','11111'],'0':['01110','10001','10011','10101','11001','10001','01110'],'1':['00100','01100','00100','00100','00100','00100','01110'],'2':['01110','10001','00001','00010','00100','01000','11111'],'3':['11110','00001','00001','01110','00001','00001','11110'],'4':['00010','00110','01010','10010','11111','00010','00010'],'5':['11111','10000','10000','11110','00001','00001','11110'],'6':['01110','10000','10000','11110','10001','10001','01110'],'7':['11111','00001','00010','00100','01000','01000','01000'],'8':['01110','10001','10001','01110','10001','10001','01110'],'9':['01110','10001','10001','01111','00001','00001','01110'],'.':['00000','00000','00000','00000','00000','00100','00100'],'/':['00001','00010','00010','00100','01000','01000','10000'],'·':['00000','00000','00000','00100','00100','00000','00000'],'⚑':['10000','11110','11010','11110','10000','10000','10000'],'▸':['00000','10000','11000','11100','11000','10000','00000']};
function pixelLabel(el){const label=el.textContent.trim();if(!label)return;const chars=[...label.toUpperCase().normalize('NFD').replace(/[\u0300-\u036f]/g,'')];if(!chars.length){el.textContent=label;return}const ns='http://www.w3.org/2000/svg',svg=document.createElementNS(ns,'svg');svg.setAttribute('viewBox',`0 0 ${chars.length*6-1} 7`);svg.setAttribute('width',`${(chars.length*6-1)/7}em`);svg.setAttribute('aria-hidden','true');svg.classList.add('pixel-label');chars.forEach((c,i)=>(glyphs[c]||[]).forEach((row,y)=>[...row].forEach((v,x)=>{if(v==='1'){let r=document.createElementNS(ns,'rect');r.setAttribute('x',i*6+x);r.setAttribute('y',y);r.setAttribute('width',1);r.setAttribute('height',1);svg.appendChild(r)}})));el.setAttribute('aria-label',label);el.replaceChildren(svg)}
document.querySelectorAll('.pixel').forEach(pixelLabel);
const buttons = document.querySelectorAll('[data-tab]');
function selectTab(tab) {
  buttons.forEach(button => {
    const active = button.dataset.tab === tab;
    button.setAttribute('aria-selected', String(active));
    document.getElementById(button.dataset.tab).hidden = !active;
  });
  if (tab === 'sessions') { refreshNodes(); scheduleSessionPoll(0); }
  else stopSessionPoll();
}
buttons.forEach(button => button.addEventListener('click', () => selectTab(button.dataset.tab)));
document.getElementById('theme').addEventListener('change', event => {
  const gentle = event.target.value === 'gentle';
  document.body.classList.toggle('gentle', gentle);
  document.getElementById('avatar').src = gentle ? 'assets/gentleman-cut.png' : 'assets/avatar-cut.png';
});
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
glyphs[':']=['00000','00100','00100','00000','00100','00100','00000'];
glyphs['-']=['00000','00000','00000','11111','00000','00000','00000'];
function pairing(value) {
  document.getElementById('pairing').hidden = !value.active;
  document.getElementById('workspace').hidden = value.active;
  if (value.active) {
    const fingerprint = document.getElementById('fingerprint');
    fingerprint.replaceChildren();
    fingerprint.setAttribute('aria-label', value.fingerprint);
    for (const part of value.fingerprint.match(/.{1,16}/g) || []) {
      const line = document.createElement('span'); line.textContent = part; pixelLabel(line); fingerprint.append(line);
    }
    document.getElementById('endpoint').textContent = value.endpoint;
  }
}
let online = false, streaming = false, chatId = null, terminalBeforeReturn = false;
const input = document.getElementById('chat-input'), send = document.getElementById('chat-send'), stop = document.getElementById('chat-stop');
function chatControls() { input.disabled = !online || streaming; send.disabled = !online || streaming; stop.hidden = !streaming; stop.disabled = !chatId; }
function renderTranscript(messages) {
  const container = document.getElementById('transcript');
  container.replaceChildren();
  for (const message of messages) {
    const item = document.createElement('article'); item.className = 'chat-message ' + message.role;
    const text = document.createElement('div'); text.className = 'chat-text'; text.textContent = message.text; item.append(text);
    for (const line of message.lines) { const el = document.createElement('div'); el.className = 'chat-' + line.kind; el.textContent = line.kind === 'tool' ? '· ' + line.text : line.text; item.append(el); }
    container.append(item);
  }
  container.scrollTop = container.scrollHeight;
}
document.getElementById('chat-form').addEventListener('submit', async event => {
  event.preventDefault(); if (!online || streaming) return;
  const text = input.value;
  streaming = true; terminalBeforeReturn = false; chatId = null; chatControls();
  document.getElementById('chat-error').textContent = '';
  try {
    const id = await invoke('chat_send', { text });
    input.value = '';
    if (!terminalBeforeReturn) chatId = id;
  } catch (error) { streaming = false; document.getElementById('chat-error').textContent = String(error); }
  chatControls();
});
input.addEventListener('keydown', event => { if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) { event.preventDefault(); document.getElementById('chat-form').requestSubmit(); } });
stop.addEventListener('click', async () => { if (chatId) { stop.disabled = true; try { await invoke('chat_cancel', { chatId }); } catch (error) { document.getElementById('chat-error').textContent = String(error); chatControls(); } } });
function chatEvent(value) {
  renderTranscript(value.messages);
  if (value.kind === 'final' || value.kind === 'error') { streaming = false; chatId = null; terminalBeforeReturn = true; }
  chatControls();
}
function connection(value) {
  online = value.state === 'Conectado'; chatControls();
  document.getElementById('connection').textContent = value.state + (value.reason ? ' · ' + value.reason : '');
  if (value.state === 'Conectado') refresh();
}
let refreshVersion = 0;
async function refresh() {
  const version = ++refreshVersion;
  try {
    const result = await invoke('attention_list');
    if (version !== refreshVersion) return;
    document.getElementById('attention-error').textContent = '';
    const c = result.counts;
    document.getElementById('counts').textContent = `⚑ ${c.attention} pendientes · Te necesita: ${c.needs_you} · Falló: ${c.failed} · Terminó: ${c.finished} · Aviso: ${c.notice}`;
    const container = document.getElementById('items');
    container.replaceChildren();
    for (const item of result.items) {
      const card = document.createElement('article'); card.className = 'attention-card';
      const title = document.createElement('h3'); title.textContent = item.title; card.append(title);
      const meta = document.createElement('p'); meta.textContent = `${item.node} · ${item.session} · ${item.kind_label} · ${item.age}`; card.append(meta);
      if (item.detail) { const detail = document.createElement('p'); detail.textContent = item.detail; card.append(detail); }
      const note = document.createElement('input'); note.placeholder = 'Nota opcional'; note.setAttribute('aria-label', 'Nota opcional'); card.append(note);
      for (const [label, dismiss] of [['Resolver', false], ['Descartar', true]]) {
        const button = document.createElement('button'); button.textContent = label;
        button.addEventListener('click', async () => {
          button.disabled = true;
          try { await invoke('attention_resolve', { id: item.id, note: note.value || null, dismiss }); await refresh(); }
          catch (error) { document.getElementById('attention-error').textContent = String(error); }
          finally { button.disabled = false; }
        });
        card.append(button);
      }
      container.append(card);
    }
    if (!result.items.length) container.textContent = 'No hay pendientes.';
  } catch (error) { if (version === refreshVersion) document.getElementById('attention-error').textContent = String(error); }
}
const nodeSelect = document.getElementById('session-node');
const sessionError = document.getElementById('session-error');
let selectedSession = null, sessionCursor = null, sessionGeneration = 0, sessionTimer = null, sessionInflight = false, questionSignature = null, nodeVersion = 0, listVersion = 0;
function sessionTabOpen() { return !document.getElementById('sessions').hidden; }
function stopSessionPoll() { clearTimeout(sessionTimer); sessionTimer = null; }
function scheduleSessionPoll(delay = 3000) {
  stopSessionPoll();
  if (sessionTabOpen() && selectedSession) sessionTimer = setTimeout(pollSession, delay);
}
function leaveSession() {
  sessionGeneration++; selectedSession = null; sessionCursor = null; questionSignature = null; stopSessionPoll();
  document.getElementById('session-reader').hidden = true;
  document.getElementById('session-lines').replaceChildren();
  document.getElementById('session-questions').replaceChildren();
}
async function refreshNodes() {
  const version = ++nodeVersion;
  try {
    const nodes = await invoke('nodes_list');
    if (version !== nodeVersion) return;
    const old = nodeSelect.value;
    nodeSelect.replaceChildren(...nodes.map(node => { const option = document.createElement('option'); option.value = node; option.textContent = node; return option; }));
    if (nodes.includes(old)) nodeSelect.value = old;
    else if (old) leaveSession();
    await refreshSessions();
  } catch (error) { if (version === nodeVersion) sessionError.textContent = String(error); }
}
function sessionAge(since) {
  const time = typeof since === 'number' ? since : Date.parse(since);
  if (!Number.isFinite(time)) return String(since ?? '');
  const seconds = Math.max(0, Math.floor((Date.now() - time) / 1000));
  if (seconds < 60) return `hace ${seconds} s`;
  if (seconds < 3600) return `hace ${Math.floor(seconds / 60)} min`;
  if (seconds < 86400) return `hace ${Math.floor(seconds / 3600)} h`;
  return `hace ${Math.floor(seconds / 86400)} d`;
}
async function refreshSessions() {
  const version = ++listVersion, node = nodeSelect.value;
  const container = document.getElementById('session-list');
  if (!node) { container.textContent = 'No hay nodos configurados.'; return; }
  try {
    const result = await invoke('session_list', { node });
    if (version !== listVersion || node !== nodeSelect.value) return;
    sessionError.textContent = ''; container.replaceChildren();
    for (const session of result.sessions) {
      const button = document.createElement('button'); button.type = 'button'; button.className = 'session-card';
      button.textContent = `${session.id} · ${session.state} · ${session.title} · ${session.cwd} · ${sessionAge(session.since)}`;
      button.addEventListener('click', () => openReader(node, session.id)); container.append(button);
    }
    if (!result.sessions.length) container.textContent = 'No hay sesiones.';
  } catch (error) { if (version === listVersion && node === nodeSelect.value) sessionError.textContent = String(error); }
}
function openReader(node, session) {
  leaveSession(); selectedSession = { node, session }; sessionGeneration++;
  document.getElementById('session-reader').hidden = false;
  document.getElementById('session-heading').textContent = `${node} · ${session}`;
  sessionError.textContent = ''; scheduleSessionPoll(0);
}
function appendSessionLine(line) {
  const el = document.createElement('div'); el.className = 'session-line session-' + line.type;
  el.textContent = line.type === 'ask' ? line.value.text : line.value;
  document.getElementById('session-lines').append(el);
}
function renderQuestions(questions, current, generation) {
  const signature = JSON.stringify(questions);
  if (signature === questionSignature) return;
  questionSignature = signature;
  const container = document.getElementById('session-questions'); container.replaceChildren();
  for (const line of questions) {
    if (line.type !== 'ask') continue;
    const question = line.value, box = document.createElement('div'); box.className = 'session-question';
    const label = document.createElement('p'); label.textContent = question.text; box.append(label);
    async function answer(choice, value = null) {
      for (const control of box.querySelectorAll('button,input,textarea')) control.disabled = true;
      try {
        const result = await invoke('session_answer', { ...current, questionId: question.id, answer: choice, value });
        if (!result.ok) throw new Error('La respuesta no fue aceptada');
        if (generation === sessionGeneration) { box.remove(); scheduleSessionPoll(0); }
      } catch (error) { if (generation === sessionGeneration) { sessionError.textContent = String(error); for (const control of box.querySelectorAll('button,input,textarea')) control.disabled = false; } }
    }
    function addButton(label, choice, value = null) { const button = document.createElement('button'); button.type = 'button'; button.textContent = label; button.addEventListener('click', () => answer(choice, value)); box.append(button); }
    if (question.kind === 'confirm') { addButton('Sí', 'yes'); addButton('No', 'no'); }
    else if (question.kind === 'select') for (const option of question.options) addButton(option, 'value', option);
    else { const input = document.createElement(question.kind === 'editor' ? 'textarea' : 'input'); input.setAttribute('aria-label', 'Respuesta'); box.append(input); const button = document.createElement('button'); button.type = 'button'; button.textContent = 'Responder'; button.addEventListener('click', () => answer('value', input.value)); box.append(button); }
    addButton('Cancelar', 'cancel'); container.append(box);
  }
}
async function pollSession() {
  const current = selectedSession, generation = sessionGeneration;
  if (!current || !sessionTabOpen()) return;
  if (sessionInflight) { scheduleSessionPoll(); return; }
  sessionInflight = true;
  try {
    const result = await invoke('session_read', { ...current, since: sessionCursor });
    if (generation !== sessionGeneration || !sessionTabOpen()) return;
    sessionCursor = result.cursor; sessionError.textContent = '';
    for (const line of result.lines) appendSessionLine(line);
    renderQuestions(result.questions, current, generation);
    const lines = document.getElementById('session-lines'); lines.scrollTop = lines.scrollHeight;
  } catch (error) { if (generation === sessionGeneration) sessionError.textContent = String(error); }
  finally { sessionInflight = false; if (selectedSession && sessionTabOpen()) scheduleSessionPoll(); }
}
nodeSelect.addEventListener('change', () => { leaveSession(); refreshSessions(); });
document.getElementById('sessions-refresh').addEventListener('click', refreshNodes);
document.getElementById('session-back').addEventListener('click', leaveSession);
document.getElementById('session-send').addEventListener('submit', async event => {
  event.preventDefault(); const current = selectedSession, text = document.getElementById('session-text');
  if (!current || !text.value.trim()) return;
  const button = event.currentTarget.querySelector('button'); button.disabled = true;
  try { const result = await invoke('session_send', { ...current, text: text.value }); if (!result.accepted) throw new Error('El mensaje no fue aceptado'); text.value = ''; scheduleSessionPoll(0); }
  catch (error) { sessionError.textContent = String(error); } finally { button.disabled = false; }
});
document.getElementById('session-open').addEventListener('submit', async event => {
  event.preventDefault(); const node = nodeSelect.value, button = event.currentTarget.querySelector('button'); if (!node) return;
  button.disabled = true;
  try { const result = await invoke('session_open', { node, cwd: document.getElementById('session-cwd').value, title: document.getElementById('session-title').value || null, prompt: document.getElementById('session-prompt').value || null }); await refreshSessions(); if (node === nodeSelect.value) openReader(node, result.session); }
  catch (error) { sessionError.textContent = String(error); } finally { button.disabled = false; }
});
document.getElementById('session-close').addEventListener('click', async event => {
  const current = selectedSession; if (!current || !window.confirm('Cerrar termina la sesión. ¿Continuar?')) return;
  event.currentTarget.disabled = true;
  try { const result = await invoke('session_close', current); if (!result.ok) throw new Error('No se pudo cerrar la sesión'); if (selectedSession === current) leaveSession(); await refreshSessions(); }
  catch (error) { sessionError.textContent = String(error); } finally { event.currentTarget.disabled = false; }
});
async function init() {
  await listen('chat-event', event => chatEvent(event.payload));
  await listen('show-pending', () => selectTab('pending'));
  await listen('pairing', event => pairing(event.payload));
  await listen('conn-state', event => connection(event.payload));
  await listen('attention-changed', refresh);
  const snapshot = await invoke('bridge_snapshot');
  if (snapshot.pairing) pairing(snapshot.pairing);
  if (snapshot['conn-state']) connection(snapshot['conn-state']);
}
init().catch(error => { document.getElementById('connection').textContent = 'Sin conexión · ' + error; });
