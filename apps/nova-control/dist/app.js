document.addEventListener('contextmenu', event => event.preventDefault());
document.addEventListener('dragstart', event => event.preventDefault());
document.addEventListener('wheel', event => { if (event.ctrlKey) event.preventDefault(); }, { passive: false });
document.addEventListener('keydown', event => {
  const key = event.key.toLowerCase();
  if (key === 'f5' || key === 'f12' || (event.ctrlKey && (['r', 'p', 'f', '+', '-', '=', '0'].includes(key) || (event.shiftKey && ['i', 'j', 'c'].includes(key))))) event.preventDefault();
});
const glyphs={A:['01110','10001','10001','11111','10001','10001','10001'],B:['11110','10001','10001','11110','10001','10001','11110'],C:['01111','10000','10000','10000','10000','10000','01111'],D:['11110','10001','10001','10001','10001','10001','11110'],E:['11111','10000','10000','11110','10000','10000','11111'],F:['11111','10000','10000','11110','10000','10000','10000'],G:['01111','10000','10000','10111','10001','10001','01111'],H:['10001','10001','10001','11111','10001','10001','10001'],I:['11111','00100','00100','00100','00100','00100','11111'],J:['00111','00010','00010','00010','10010','10010','01100'],K:['10001','10010','10100','11000','10100','10010','10001'],L:['10000','10000','10000','10000','10000','10000','11111'],M:['10001','11011','10101','10101','10001','10001','10001'],N:['10001','11001','10101','10011','10001','10001','10001'],O:['01110','10001','10001','10001','10001','10001','01110'],P:['11110','10001','10001','11110','10000','10000','10000'],Q:['01110','10001','10001','10001','10101','10010','01101'],R:['11110','10001','10001','11110','10100','10010','10001'],S:['01111','10000','10000','01110','00001','00001','11110'],T:['11111','00100','00100','00100','00100','00100','00100'],U:['10001','10001','10001','10001','10001','10001','01110'],V:['10001','10001','10001','10001','10001','01010','00100'],W:['10001','10001','10001','10101','10101','10101','01010'],X:['10001','10001','01010','00100','01010','10001','10001'],Y:['10001','10001','01010','00100','00100','00100','00100'],Z:['11111','00001','00010','00100','01000','10000','11111'],'0':['01110','10001','10011','10101','11001','10001','01110'],'1':['00100','01100','00100','00100','00100','00100','01110'],'2':['01110','10001','00001','00010','00100','01000','11111'],'3':['11110','00001','00001','01110','00001','00001','11110'],'4':['00010','00110','01010','10010','11111','00010','00010'],'5':['11111','10000','10000','11110','00001','00001','11110'],'6':['01110','10000','10000','11110','10001','10001','01110'],'7':['11111','00001','00010','00100','01000','01000','01000'],'8':['01110','10001','10001','01110','10001','10001','01110'],'9':['01110','10001','10001','01111','00001','00001','01110'],'.':['00000','00000','00000','00000','00000','00100','00100'],'/':['00001','00010','00010','00100','01000','01000','10000'],'·':['00000','00000','00000','00100','00100','00000','00000'],'⚑':['10000','11110','11010','11110','10000','10000','10000'],'▸':['00000','10000','11000','11100','11000','10000','00000']};
function pixelLabel(el){const label=el.textContent.trim();if(!label)return;const chars=[...label.toUpperCase().normalize('NFD').replace(/[\u0300-\u036f]/g,'')];if(!chars.length){el.textContent=label;return}const ns='http://www.w3.org/2000/svg',svg=document.createElementNS(ns,'svg');svg.setAttribute('viewBox',`0 0 ${chars.length*6-1} 7`);svg.setAttribute('width',`${(chars.length*6-1)/7}em`);svg.setAttribute('aria-hidden','true');svg.classList.add('pixel-label');chars.forEach((c,i)=>(glyphs[c]||[]).forEach((row,y)=>[...row].forEach((v,x)=>{if(v==='1'){let r=document.createElementNS(ns,'rect');r.setAttribute('x',i*6+x);r.setAttribute('y',y);r.setAttribute('width',1);r.setAttribute('height',1);svg.appendChild(r)}})));el.setAttribute('aria-label',label);el.replaceChildren(svg)}
document.querySelectorAll('.pixel').forEach(pixelLabel);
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
let typingTimer;
function reportPresence(active) { invoke('presence', { active }).catch(() => {}); }
input.addEventListener('focus', () => reportPresence(true));
input.addEventListener('input', () => {
  if (!typingTimer) {
    reportPresence(true);
    typingTimer = setTimeout(() => { typingTimer = null; }, 250);
  }
});
document.addEventListener('visibilitychange', () => {
  if (document.hidden) { clearTimeout(typingTimer); typingTimer = null; reportPresence(false); }
  else if (document.activeElement === input) reportPresence(true);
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
  if (online && !document.hidden && document.activeElement === input) reportPresence(true);
  document.getElementById('connection').textContent = value.state + (value.reason ? ' · ' + value.reason : '');
}
async function init() {
  let transcriptEvents = 0;
  await listen('chat-event', event => { transcriptEvents++; chatEvent(event.payload); });
  await listen('nova-push', event => { transcriptEvents++; renderTranscript(event.payload.messages); });
  await listen('pairing', event => pairing(event.payload));
  await listen('conn-state', event => connection(event.payload));
  const version = transcriptEvents;
  const snapshot = await invoke('bridge_snapshot');
  if (version === transcriptEvents && snapshot.messages) renderTranscript(snapshot.messages);
  if (snapshot.pairing) pairing(snapshot.pairing);
  if (snapshot['conn-state']) connection(snapshot['conn-state']);
}
init().catch(error => { document.getElementById('connection').textContent = 'Sin conexión · ' + error; });
