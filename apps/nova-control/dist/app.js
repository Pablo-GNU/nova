document.addEventListener('contextmenu', event => event.preventDefault());
document.addEventListener('dragstart', event => event.preventDefault());
document.addEventListener('wheel', event => { if (event.ctrlKey) event.preventDefault(); }, { passive: false });
document.addEventListener('keydown', event => {
  const key = event.key.toLowerCase();
  if (key === 'f5' || key === 'f12' || (event.ctrlKey && (['r', 'p', 'f', '+', '-', '=', '0'].includes(key) || (event.shiftKey && ['i', 'j', 'c'].includes(key))))) event.preventDefault();
});
const glyphs={A:['01110','10001','10001','11111','10001','10001','10001'],B:['11110','10001','10001','11110','10001','10001','11110'],C:['01111','10000','10000','10000','10000','10000','01111'],D:['11110','10001','10001','10001','10001','10001','11110'],E:['11111','10000','10000','11110','10000','10000','11111'],F:['11111','10000','10000','11110','10000','10000','10000'],G:['01111','10000','10000','10111','10001','10001','01111'],H:['10001','10001','10001','11111','10001','10001','10001'],I:['11111','00100','00100','00100','00100','00100','11111'],J:['00111','00010','00010','00010','10010','10010','01100'],K:['10001','10010','10100','11000','10100','10010','10001'],L:['10000','10000','10000','10000','10000','10000','11111'],M:['10001','11011','10101','10101','10001','10001','10001'],N:['10001','11001','10101','10011','10001','10001','10001'],O:['01110','10001','10001','10001','10001','10001','01110'],P:['11110','10001','10001','11110','10000','10000','10000'],Q:['01110','10001','10001','10001','10101','10010','01101'],R:['11110','10001','10001','11110','10100','10010','10001'],S:['01111','10000','10000','01110','00001','00001','11110'],T:['11111','00100','00100','00100','00100','00100','00100'],U:['10001','10001','10001','10001','10001','10001','01110'],V:['10001','10001','10001','10001','10001','01010','00100'],W:['10001','10001','10001','10101','10101','10101','01010'],X:['10001','10001','01010','00100','01010','10001','10001'],Y:['10001','10001','01010','00100','00100','00100','00100'],Z:['11111','00001','00010','00100','01000','10000','11111'],'0':['01110','10001','10011','10101','11001','10001','01110'],'1':['00100','01100','00100','00100','00100','00100','01110'],'2':['01110','10001','00001','00010','00100','01000','11111'],'3':['11110','00001','00001','01110','00001','00001','11110'],'4':['00010','00110','01010','10010','11111','00010','00010'],'5':['11111','10000','10000','11110','00001','00001','11110'],'6':['01110','10000','10000','11110','10001','10001','01110'],'7':['11111','00001','00010','00100','01000','01000','01000'],'8':['01110','10001','10001','01110','10001','10001','01110'],'9':['01110','10001','10001','01111','00001','00001','01110'],'.':['00000','00000','00000','00000','00000','00100','00100'],'/':['00001','00010','00010','00100','01000','01000','10000'],'·':['00000','00000','00000','00100','00100','00000','00000'],'⚑':['10000','11110','11010','11110','10000','10000','10000'],'▸':['00000','10000','11000','11100','11000','10000','00000']};
function pixelLabel(el){const label=el.textContent.trim();if(!label)return;const chars=[...label.toUpperCase().normalize('NFD').replace(/[\u0300-\u036f]/g,'')];if(!chars.length){el.textContent=label;return}const ns='http://www.w3.org/2000/svg',svg=document.createElementNS(ns,'svg');svg.setAttribute('viewBox',`0 0 ${chars.length*6-1} 7`);svg.setAttribute('width',`${(chars.length*6-1)/7}em`);svg.setAttribute('aria-hidden','true');svg.classList.add('pixel-label');chars.forEach((c,i)=>(glyphs[c]||[]).forEach((row,y)=>[...row].forEach((v,x)=>{if(v==='1'){let r=document.createElementNS(ns,'rect');r.setAttribute('x',i*6+x);r.setAttribute('y',y);r.setAttribute('width',1);r.setAttribute('height',1);svg.appendChild(r)}})));el.setAttribute('aria-label',label);el.replaceChildren(svg)}

glyphs[':']=['00000','00100','00100','00000','00100','00100','00000'];
glyphs['-']=['00000','00000','00000','11111','00000','00000','00000'];
const conversationTitle = document.getElementById('conversation-title');
if (conversationTitle) pixelLabel(conversationTitle);
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const Comic = window.Comic;
const frame = document.getElementById('workspace');
const panel = document.getElementById('pairing');
const input = document.getElementById('chat-input');
const send = document.getElementById('chat-send');
const stop = document.getElementById('chat-stop');
const form = document.getElementById('chat-form');
const led = document.getElementById('connection');
let online = false, streaming = false, chatId = null, sending = false;
let currentText = '', pushId = null, queuedEvents = [], currentAsks = [];
let changingConversation = false, initialSnapshotReady = false, conversationUncertain = false, mutationEvents = [];
let connectionState = 'Conectando';
let conversations = null;
const seenAsks = new Set(), asksByAttention = new Map(), resolvedAttention = new Set();
function attentionChanged(value) {
  const item = value && value.item;
  if (!item || item.resolved_at == null) return;
  resolvedAttention.add(item.id);
  const ask = asksByAttention.get(item.id);
  if (ask) { ask.resolved = true; Comic.refreshAsks(); }
}
async function answerAsk(ask, choice) {
  if (changingConversation || ask.busy || ask.resolved || !online || !ask.options.includes(choice)) return;
  ask.busy = true;
  controls();
  Comic.refreshAsks();
  try {
    if (!ask.answered) {
      await invoke('answer_ask', {node: ask.node, session: ask.session, questionId: ask.question_id, attentionId: ask.attention_id, value: choice});
      ask.answered = true;
      ask.choice = choice;
      if (currentAsks.includes(ask)) {
        archiveCurrent();
        Comic.clearCurrent();
      }
      Comic.addHistory({who: 'user', text: choice});
    }
    await invoke('resolve_ask', {attentionId: ask.attention_id});
    ask.resolved = true;
    ask.error = '';
  } catch (error) {
    ask.error = String(error);
  } finally {
    ask.busy = false;
    Comic.refreshAsks();
    controls();
  }
}
let theme = 'linux-1';
try { if (localStorage.getItem('nova.avatar') === 'gentleman') theme = 'gentleman'; } catch (_) {}
Comic.init(frame);
function applyTheme() {
  Comic.setTheme(theme);
  panel.classList.toggle('gentle', theme === 'gentleman');
}
applyTheme();
frame.querySelector('.toggle').addEventListener('click', () => {
  theme = theme === 'linux-1' ? 'gentleman' : 'linux-1';
  try { localStorage.setItem('nova.avatar', theme); } catch (_) {}
  applyTheme();
});
panel.hidden = false;
frame.hidden = true;
function pairing(value) {
  panel.hidden = !value.active;
  frame.hidden = value.active;
  if (value.active) {
    const fingerprint = document.getElementById('fingerprint');
    fingerprint.replaceChildren();
    fingerprint.setAttribute('aria-label', value.fingerprint);
    for (const part of (value.fingerprint || '').match(/.{1,16}/g) || []) {
      const line = document.createElement('span');
      line.textContent = part;
      pixelLabel(line);
      fingerprint.append(line);
    }
    document.getElementById('endpoint').textContent = value.endpoint || '';
  } else {
    Comic.relayout();
  }
}
function controls() {
  input.disabled = !online || !initialSnapshotReady || streaming || changingConversation || conversationUncertain;
  send.disabled = input.disabled;
  led.textContent = conversationUncertain ? `${connectionState} · Conversación incierta: elegí Nueva o Retomar` : connectionState;
  stop.hidden = !streaming;
  stop.disabled = !chatId;
  if (conversations) conversations.update();
}
function canChangeConversation() {
  return online && initialSnapshotReady && !streaming && !changingConversation && ![...asksByAttention.values()].some(ask => ask.busy);
}
async function mutateConversation(name, args) {
  if (!canChangeConversation()) throw new Error('Esperá a que termine la operación actual.');
  changingConversation = true;
  mutationEvents = [];
  controls();
  let snapshot, applied = false;
  try {
    snapshot = await invoke(name, args);
    if (!snapshot || !Array.isArray(snapshot.messages) || !Number.isSafeInteger(snapshot.transcript_version)) throw new Error('Respuesta de conversación inválida');
    Comic.resetConversation();
    currentText = ''; currentAsks = []; pushId = null; chatId = null; queuedEvents = [];
    seenAsks.clear(); asksByAttention.clear();
    restoreMessages(snapshot.messages);
    applied = true;
    conversationUncertain = false;
  } catch (error) {
    conversationUncertain = true;
    throw error;
  } finally {
    const pending = mutationEvents; mutationEvents = [];
    const representedPushes = new Set(applied ? snapshot.messages.filter(message => message.origin === 'push' && typeof message.chat_id === 'string').map(message => message.chat_id) : []);
    changingConversation = false;
    for (const [handler, payload] of pending) {
      if (!applied || !Number.isSafeInteger(payload.version) || payload.version > snapshot.transcript_version || (handler === pushEvent && !representedPushes.has(payload.chat_id))) handler(payload);
    }
    controls();
  }
}
if (window.Conversations) conversations = window.Conversations.create({invoke, canChange: canChangeConversation, mutate: mutateConversation});
const settings = window.Settings ? window.Settings.create({invoke}) : null;
if (settings) {
  listen('open-settings', () => settings.open());
  listen('widget-changed', event => settings.widgetChanged(event.payload));
}
function archiveCurrent() {
  if (currentText || currentAsks.length) Comic.addHistory(currentAsks.length ? {who: 'nova', text: currentText, asks: currentAsks, onAnswer: answerAsk} : {who: 'nova', text: currentText});
  currentText = '';
  currentAsks = [];
}
function showError(message) {
  currentText = String(message);
  Comic.setCurrent({text: currentText, streaming: false});
  Comic.setState('idle');
}
form.addEventListener('submit', async event => {
  event.preventDefault();
  const text = input.value.trim();
  if (!online || !initialSnapshotReady || streaming || changingConversation || conversationUncertain || !text) return;
  if (Comic.navigateQuestions?.(text)) { input.value = ''; return; }
  const command = window.Conversations && window.Conversations.classify(text);
  if (command) {
    if (!canChangeConversation()) return;
    input.value = '';
    if (command === 'new') await conversations.newConversation();
    else await conversations.open();
    return;
  }
  archiveCurrent();
  Comic.addHistory({who: 'user', text});
  Comic.clearCurrent();
  Comic.setState('thinking');
  pushId = null;
  streaming = true;
  sending = true;
  chatId = null;
  queuedEvents = [];
  input.value = '';
  controls();
  try {
    const id = await invoke('chat_send', {text});
    chatId = id;
    sending = false;
    const queued = queuedEvents;
    queuedEvents = [];
    for (const value of queued) chatEvent(value);
  } catch (error) {
    sending = false;
    streaming = false;
    queuedEvents = [];
    showError(error);
  }
  controls();
});
input.addEventListener('keydown', event => {
  if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    form.requestSubmit();
  }
});
stop.addEventListener('click', async () => {
  if (!chatId) return;
  stop.disabled = true;
  try {
    // Tauri maps the Rust chat_id argument to camelCase; keep the wire name too.
    await invoke('chat_cancel', {chat_id: chatId, chatId});
  } catch (error) {
    showError(error);
    controls();
  }
});
let typingTimer;
function reportPresence(active) { invoke('presence', {active}).catch(() => {}); }
input.addEventListener('focus', () => reportPresence(true));
input.addEventListener('input', () => {
  if (!typingTimer) {
    reportPresence(true);
    typingTimer = setTimeout(() => { typingTimer = null; }, 250);
  }
});
document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    clearTimeout(typingTimer);
    typingTimer = null;
    reportPresence(false);
  } else if (document.activeElement === input) reportPresence(true);
});
window.addEventListener('resize', () => Comic.relayout());
function chatEvent(value) {
  if (sending && chatId === null) { queuedEvents.push(value); return; }
  if (!streaming || value.chat_id !== chatId) return;
  if (value.kind === 'delta') {
    currentText += value.text;
    Comic.setCurrent({text: currentText, streaming: true});
    Comic.setState('speaking');
  } else if (value.kind === 'tool') {
    Comic.setState('thinking');
  } else if (value.kind === 'final') {
    currentText = value.aborted && !value.text ? 'Detenido' : value.text;
    Comic.setCurrent({text: currentText, streaming: false});
    Comic.setState('idle');
    streaming = false;
    chatId = null;
  } else if (value.kind === 'error' || value.kind === 'cancelled') {
    showError(value.code === 'cancelled' || value.kind === 'cancelled' ? 'Detenido' : value.message);
    streaming = false;
    chatId = null;
  }
  controls();
}
function registerAsks(asks) {
  return Array.isArray(asks) ? asks.filter(ask => {
    if (!ask || typeof ask.node !== 'string' || typeof ask.session !== 'string' || typeof ask.question_id !== 'string' || !Number.isSafeInteger(ask.attention_id) || !Array.isArray(ask.options) || !ask.options.length || !ask.options.every(option => typeof option === 'string')) return false;
    const key = JSON.stringify([ask.node, ask.session, ask.question_id]);
    if (seenAsks.has(key) || resolvedAttention.has(ask.attention_id)) return false;
    seenAsks.add(key);
    asksByAttention.set(ask.attention_id, ask);
    return true;
  }) : [];
}
function pushEvent(value) {
  if (pushId !== value.chat_id) {
    archiveCurrent();
    pushId = value.chat_id;
  }
  if (value.kind === 'delta') {
    currentText += value.text;
    Comic.setCurrent({text: currentText, streaming: true, ping: true});
    Comic.setState('speaking');
  } else if (value.kind === 'tool') {
    Comic.setState('thinking');
  } else if (value.kind === 'final') {
    currentText = value.aborted && !value.text ? 'Detenido' : value.text;
    currentAsks = registerAsks(value.asks);
    Comic.setCurrent(currentAsks.length ? {text: currentText, streaming: false, ping: true, asks: currentAsks, onAnswer: answerAsk} : {text: currentText, streaming: false, ping: true});
    Comic.setState('idle');
  } else if (value.kind === 'error' || value.kind === 'cancelled') {
    currentText = value.code === 'cancelled' || value.kind === 'cancelled' ? 'Detenido' : String(value.message);
    Comic.setCurrent({text: currentText, streaming: false, ping: true});
    Comic.setState('idle');
  }
}
function connection(value) {
  online = value.state === 'Conectado';
  connectionState = value.state;
  led.title = value.reason || '';
  led.dataset.state = online ? 'connected' : value.state === 'Conectando' ? 'connecting' : 'offline';
  controls();
  if (online && !document.hidden && document.activeElement === input) reportPresence(true);
}
function restoreMessages(messages) {
  const visible = messages.filter(message => message.role === 'user' || message.role === 'assistant');
  for (let i = 0; i < visible.length; i++) {
    const message = visible[i];
    const error = (message.lines || []).filter(line => line.kind === 'error').map(line => line.text).join('\n');
    const text = [message.text, error].filter(Boolean).join('\n');
    const asks = message.origin === 'push' ? registerAsks(message.asks) : [];
    if (!text && !asks.length) continue;
    if (i === visible.length - 1 && message.role === 'assistant') {
      currentText = text;
      currentAsks = asks;
      Comic.setCurrent(asks.length ? {text, streaming: false, ping: true, asks, onAnswer: answerAsk} : {text, streaming: false, ping: message.origin === 'push'});
    } else Comic.addHistory(asks.length ? {who: 'nova', text, asks, onAnswer: answerAsk} : {who: message.role === 'user' ? 'user' : 'nova', text});
  }
}
async function init() {
  let transcriptEvents = 0, pairingEvents = 0, connectionEvents = 0, loading = true;
  const pending = [];
  function receive(handler, payload) {
    transcriptEvents++;
    if (loading) pending.push([handler, payload]);
    else if (changingConversation) mutationEvents.push([handler, payload]);
    else handler(payload);
  }
  await listen('chat-event', event => receive(chatEvent, event.payload));
  await listen('nova-push', event => receive(pushEvent, event.payload));
  await listen('attention-changed', event => attentionChanged(event.payload));
  await listen('pairing', event => { pairingEvents++; pairing(event.payload); });
  await listen('conn-state', event => { connectionEvents++; connection(event.payload); });
  const versions = [transcriptEvents, pairingEvents, connectionEvents];
  const snapshot = await invoke('bridge_snapshot');
  conversationUncertain = snapshot.conversation_uncertain === true;
  const versioned = Number.isSafeInteger(snapshot.transcript_version);
  if (snapshot.messages && (versioned || (versions[0] === 0 && transcriptEvents === 0))) restoreMessages(snapshot.messages);
  loading = false;
  for (const [handler, payload] of pending) {
    if (!versioned || !Number.isSafeInteger(payload.version) || payload.version > snapshot.transcript_version) handler(payload);
  }
  if (versions[1] === pairingEvents && snapshot.pairing) pairing(snapshot.pairing);
  if (versions[2] === connectionEvents && snapshot['conn-state']) connection(snapshot['conn-state']);
  initialSnapshotReady = true;
  controls();
}
controls();
init().catch(error => { connection({state: 'Sin conexión', reason: String(error)}); });
