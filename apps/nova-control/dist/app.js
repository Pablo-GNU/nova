document.addEventListener('contextmenu', event => event.preventDefault());
document.addEventListener('dragstart', event => event.preventDefault());
document.addEventListener('wheel', event => { if (event.ctrlKey) event.preventDefault(); }, { passive: false });
document.addEventListener('keydown', event => {
  const key = event.key.toLowerCase();
  if (event.ctrlKey && (event.code === 'Space' || event.key === ' ') && !event.repeat && !event.isComposing && mic) { event.preventDefault(); startVoice('keyboard'); }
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
const mic = document.getElementById('chat-mic');
const voiceStatus = document.getElementById('voice-status');
const form = document.getElementById('chat-form');
const led = document.getElementById('connection');
let online = false;
let quietSnapshot = window.Quiet?.load() || null;
let quietKind = 'desktop';
let quietRevision = 0;
function applyQuiet(connected) {
  window.Quiet?.apply(quietSnapshot, {connected, kind: quietKind});
}
function quietChanged(snapshot) {
  quietRevision++;
  quietSnapshot = snapshot;
  applyQuiet(true);
}
function quietOffline() {
  quietRevision++;
  applyQuiet(false);
}
const turns = new Map(), ownIds = new Set();
let runningId = null, lastVersion = -1, localSeq = 0, sending = 0;
let voicePending = false, audioPlaying = false;
let changingConversation = false, initialSnapshotReady = false, conversationUncertain = false, mutationEvents = [];
let connectionState = 'Conectando';
let syncRequested = false, syncing = false;
let conversations = null, attachments = null, currentConversationId = null;
function conversationIdOf(snapshot) { return snapshot?.conversation_id || snapshot?.id || null; }
const attachmentNames = new Map();
const receivedAttachmentsKey = 'nova-received-attachments';
const RECEIVED_MATCH_WINDOW_SECONDS = 120, RECEIVED_MAPPING_LIMIT = 200;
let receivedFiles = [];
function receivedMappings() {
  try { const data = JSON.parse(localStorage.getItem(receivedAttachmentsKey) || '[]'); return Array.isArray(data) ? data.filter(x => x && typeof x.conversation === 'string' && typeof x.message === 'string' && Array.isArray(x.paths)).slice(-RECEIVED_MAPPING_LIMIT) : []; } catch (_) { return []; }
}
function messageKey(text) {
  let hash = 2166136261;
  for (const char of String(text)) { hash ^= char.codePointAt(0); hash = Math.imul(hash, 16777619); }
  return (hash >>> 0).toString(16) + ':' + String(text).length;
}
function matchReceived(all, conversation, received, saved) {
  const messages = all.filter(t => t.assistant).map((turn, index) => ({turn, key:`${index}:${messageKey(turn.assistant)}`})).filter(m => m.turn.status !== 'running');
  const mappings = saved.map(m => ({...m, paths:[...m.paths]}));
  const files = received.filter(f => f && f.from?.kind === 'core' && typeof f.name === 'string' && typeof f.path === 'string' && !/\.vista-previa\.pdf$/i.test(f.name));
  let changed = false;
  for (const file of all.some(turn => turn.status === 'running') ? [] : files) {
    const existing = mappings.find(m => m.paths.includes(file.path));
    if (existing && existing.conversation !== conversation) continue;
    const escaped = file.name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const pattern = new RegExp('(^|[^\\p{L}\\p{N}_])' + escaped + '(?=$|[^\\p{L}\\p{N}_.-])', 'u');
    const named = messages.slice().reverse().find(m => pattern.test(m.turn.assistant));
    const seconds = Number(file.received_at || file.mtime || 0);
    const prior = existing && messages.find(m => m.key === existing.message);
    const nearby = seconds && !prior ? messages.slice().reverse().find(m => m.turn.assistantAt && Math.abs(m.turn.assistantAt / 1000 - seconds) <= RECEIVED_MATCH_WINDOW_SECONDS) : null;
    const target = prior && named && prior.turn.assistant === named.turn.assistant ? prior : named || prior || nearby;
    if (!target || (existing && existing.message === target.key)) continue;
    if (existing) { existing.paths = existing.paths.filter(p => p !== file.path); changed = true; }
    let entry = mappings.find(m => m.conversation === conversation && m.message === target.key);
    if (!entry) { entry = {conversation, message:target.key, paths:[]}; mappings.push(entry); }
    if (!entry.paths.includes(file.path)) { entry.paths.push(file.path); changed = true; }
  }
  const clean = mappings.filter(m => m.paths.length).slice(-RECEIVED_MAPPING_LIMIT);
  const byMessage = new Map();
  for (const m of messages) {
    const entry = clean.find(x => x.conversation === conversation && x.message === m.key);
    byMessage.set(m.turn, entry ? entry.paths.map(p => files.find(f => f.path === p)).filter(Boolean) : []);
  }
  return {byMessage, mappings:clean, changed};
}
function persistReceived(result) {
  if (result.changed) { try { localStorage.setItem(receivedAttachmentsKey, JSON.stringify(result.mappings)); } catch (_) {} }
}
function assignReceived(all) {
  if (!currentConversationId) return new Map();
  const result = matchReceived(all, currentConversationId, receivedFiles, receivedMappings());
  persistReceived(result);
  return result.byMessage;
}
const seenAsks = new Set(), asksByAttention = new Map(), resolvedAttention = new Set();
const enrichmentRetries = new WeakSet();
async function enrichAsks(asks) {
  if (!asks.length) return;
  try {
    const list = await invoke('attention_list');
    let changed = false;
    for (const ask of asks) {
      if (asksByAttention.get(ask.attention_id) !== ask || ask.resolved || ask.question) continue;
      const item = (list?.items || []).find(item => item.id === ask.attention_id && item.question_id === ask.question_id);
      if (item?.question) { ask.question = item.question; ask.options = item.options; changed = true; }
    }
    if (changed) Comic.refreshAsks();
  } catch (_) { /* Plain buttons remain available. */ }
}
function attentionChanged(value) {
  const item = value && value.item;
  const pending = [...asksByAttention.values()].filter(ask => !ask.question && !ask.resolved && !enrichmentRetries.has(ask));
  for (const ask of pending) enrichmentRetries.add(ask);
  void enrichAsks(pending);
  if (!item || item.resolved_at == null) return;
  resolvedAttention.add(item.id);
  const ask = asksByAttention.get(item.id);
  if (ask) { ask.resolved = true; Comic.refreshAsks(); }
}
async function answerAsk(ask, choice) {
  if (changingConversation || ask.busy || ask.resolved || !online || !(typeof choice === 'string' && (ask.answered || ask.options.includes(choice)) || choice && typeof choice === 'object')) return;
  ask.busy = true;
  ask.error = '';
  controls();
  Comic.refreshAsks();
  try {
    if (!ask.answered) {
      const answer = typeof choice === 'string' ? {value: choice} : Object.fromEntries(['value', 'values', 'following'].filter(key => Object.prototype.hasOwnProperty.call(choice, key)).map(key => [key, choice[key]]));
      await invoke('answer_ask', {node: ask.node, session: ask.session, questionId: ask.question_id, attentionId: ask.attention_id, ...answer});
      const readable = answer => [...(Array.isArray(answer.values) ? answer.values : []), ...(answer.value ? [answer.value] : [])].join(', ');
      const text = [readable(answer), ...(answer.following || []).map(readable)].join('\n');
      ask.answered = true;
      ask.choice = text;
      turns.set('a' + (++localSeq), {user: text});
      renderAll();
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
const style = window.SharedStyle.createStyle({
  read: () => { try { return localStorage.getItem('nova.avatar'); } catch (_) { return null; } },
  write: value => { try { localStorage.setItem('nova.avatar', value); } catch (_) {} },
  apply: value => { theme = value; applyTheme(); },
  invoke,
  error: message => { document.getElementById('style-status').textContent = message; }
});
frame.querySelector('.toggle').addEventListener('click', () => { void style.toggle(); });
panel.hidden = false;
frame.hidden = true;
function pairing(value) {
  panel.hidden = !value.active;
  frame.hidden = value.active;
  if (value.active) {
    const error = document.getElementById('pairing-error');
    error.textContent = value.error || '';
    error.hidden = !value.error;
    document.getElementById('pairing-details').hidden = !value.fingerprint;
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
  input.disabled = !online || !initialSnapshotReady || changingConversation || conversationUncertain;
  send.disabled = input.disabled || (attachments && (!attachments.ready() || (sending && attachments.hasItems())));
  if (attachments) attachments.setEnabled(!input.disabled && !sending);
  led.textContent = conversationUncertain ? `${connectionState} · Conversación incierta: elige Nueva o Retomar` : connectionState;
  stop.hidden = !runningId;
  stop.disabled = !runningId;
  if (conversations) conversations.update();
}
function canChangeConversation() {
  return online && initialSnapshotReady && !runningId && !sending && !changingConversation && !(attachments && attachments.hasItems()) && ![...turns.values()].some(turn => turn.own && ['pending', 'queued', 'running'].includes(turn.status)) && ![...asksByAttention.values()].some(ask => ask.busy);
}
async function mutateConversation(name, args) {
  if (!canChangeConversation()) throw new Error('Espera a que termine la operación actual.');
  changingConversation = true;
  mutationEvents = [];
  controls();
  let snapshot, applied = false;
  try {
    snapshot = await invoke(name, args);
    if (!snapshot || !Array.isArray(snapshot.messages) || !Number.isSafeInteger(snapshot.transcript_version)) throw new Error('Respuesta de conversación inválida');
    turns.clear(); ownIds.clear(); attachmentNames.clear(); runningId = null; lastVersion = -1;
    seenAsks.clear(); asksByAttention.clear();
    currentConversationId = conversationIdOf(snapshot);
    restoreMessages(snapshot.messages);
    lastVersion = snapshot.transcript_version;
    applied = true;
    conversationUncertain = false;
    if (conversations?.setCurrentId) conversations.setCurrentId(currentConversationId);
  } catch (error) {
    conversationUncertain = true;
    throw error;
  } finally {
    const pending = mutationEvents; mutationEvents = [];
    const representedPushes = new Set(applied ? snapshot.messages.filter(message => message.origin === 'push' && typeof message.chat_id === 'string').map(message => message.chat_id) : []);
    changingConversation = false;
    for (const [handler, payload] of pending) {
      if (!applied || !Number.isSafeInteger(payload.version) || payload.version > snapshot.transcript_version) handler(payload);
      else if (handler === pushEvent && !representedPushes.has(payload.chat_id)) handler({...payload, version: undefined});
    }
    controls();
    if (syncRequested) void refreshConversation();
  }
  return snapshot;
}
async function refreshConversation() {
  syncRequested = true;
  if (syncing || changingConversation || !initialSnapshotReady) return;
  syncing = true;
  try {
    while (syncRequested && !changingConversation) {
      syncRequested = false;
      const snapshot = await invoke('bridge_snapshot');
      if (changingConversation) { syncRequested = true; break; }
      if (Number.isSafeInteger(snapshot.transcript_version) && snapshot.transcript_version < lastVersion) { syncRequested = true; continue; }
      seenAsks.clear(); asksByAttention.clear();
      const previousConversationId = currentConversationId;
      currentConversationId = conversationIdOf(snapshot);
      restoreMessages(snapshot.messages || []);
      lastVersion = snapshot.transcript_version;
      conversationUncertain = snapshot.conversation_uncertain === true;
      if (previousConversationId !== currentConversationId) {
        if (attachments?.hasItems()) attachments.clear();
        attachmentNames.clear();
      }
      if (conversations?.setCurrentId) conversations.setCurrentId(currentConversationId);
      controls();
    }
  } catch (error) { console.warn('No se pudo actualizar la conversación', error); }
  finally { syncing = false; }
}
if (window.Conversations) conversations = window.Conversations.create({invoke, canChange: canChangeConversation, mutate: mutateConversation});
if (window.Attachments) attachments = window.Attachments.create({conversation: () => currentConversationId, changed: controls});
const settings = window.Settings ? window.Settings.create({invoke}) : null;
window.settingsView = settings;
if (settings) {
  listen('open-settings', () => settings.open());
  listen('widget-changed', event => settings.widgetChanged(event.payload));
  listen('settings-voice-rejected', event => settings.voiceRejected(event.payload.message));
  listen('persona-changed', event => settings.personaChanged(event.payload.persona));
  listen('location-changed', event => settings.locationChanged(event.payload.location));
  listen('brain-model-changed', () => settings.brainModelChanged());
}
function showError(message) {
  turns.set('err' + (++localSeq), {assistant: String(message)});
  renderAll();
}
let voiceHeld = null, voiceToken = 0;
function voiceState(value) {
  audioPlaying = value.state === 'speaking';
  if (value.state === 'transcribing') voicePending = true;
  if (value.state === 'error' || value.state === 'idle') voicePending = false;
  if (initialSnapshotReady) renderAll();
  if (!mic || !voiceStatus) return;
  const state = ['listening', 'transcribing', 'speaking'].includes(value.state) ? value.state : 'idle';
  mic.classList.remove('voice-idle', 'voice-listening', 'voice-transcribing', 'voice-speaking');
  mic.classList.add('voice-' + state);
  const message = ['error', 'listening', 'speaking'].includes(value.state) ? value.message : '';
  voiceStatus.textContent = message || (value.state === 'error' ? 'No se pudo usar el micrófono.' : ({listening:'¡Te escucho!', transcribing:'Transcribiendo…', speaking:'Hablando…'}[state] || ''));
  voiceStatus.dataset.state = value.state === 'error' ? 'error' : state;
}
function voiceCommand(command, token) {
  invoke(command).catch(error => {
    if (token !== voiceToken) return;
    if (voiceHeld?.token === token) {
      if (voiceHeld.source === 'pointer' && mic.hasPointerCapture(voiceHeld.pointerId)) mic.releasePointerCapture(voiceHeld.pointerId);
      voiceHeld = null;
      mic.classList.remove('voice-held');
    }
    const message = error?.message || String(error);
    if (message !== 'Grabación cancelada.') voiceState({state:'error', message});
  });
}
function startVoice(source, pointerId) {
  if (voiceHeld) return;
  const token = ++voiceToken;
  voiceHeld = {source, pointerId, token};
  mic.classList.add('voice-held');
  if (source === 'pointer') {
    if (document.documentElement?.classList.contains('platform-mobile')) {
      // Touch may be implicitly captured before pointerdown; release it so leave ends the hold.
      if (mic.hasPointerCapture(pointerId)) mic.releasePointerCapture(pointerId);
    } else mic.setPointerCapture(pointerId);
  }
  voiceCommand('voice_listen_start', token);
}
function endVoice(source, cancel, pointerId) {
  if (!voiceHeld || voiceHeld.source !== source || (source === 'pointer' && pointerId !== undefined && voiceHeld.pointerId !== pointerId)) return;
  const {token} = voiceHeld;
  if (source === 'pointer' && mic.hasPointerCapture(voiceHeld.pointerId)) mic.releasePointerCapture(voiceHeld.pointerId);
  voiceHeld = null;
  mic.classList.remove('voice-held');
  if (cancel) { voicePending = false; voiceCommand('voice_listen_cancel', token); }
  else { voicePending = true; voiceCommand('voice_listen_stop', token); }
  renderAll();
}
if (mic) {
  mic.addEventListener('pointerdown', event => { if (event.button !== 0) return; event.preventDefault(); startVoice('pointer', event.pointerId); });
  mic.addEventListener('pointerup', event => endVoice('pointer', false, event.pointerId));
  mic.addEventListener('pointercancel', event => endVoice('pointer', true, event.pointerId));
  mic.addEventListener('pointerleave', event => { if (document.documentElement?.classList.contains('platform-mobile')) endVoice('pointer', false, event.pointerId); });
  mic.addEventListener('contextmenu', event => event.preventDefault());
  mic.addEventListener('selectstart', event => event.preventDefault());
  document.addEventListener('keyup', event => { if (event.code === 'Space' || event.key === ' ' || event.key === 'Control') endVoice('keyboard', false); });
  window.addEventListener('blur', () => { if (voiceHeld) endVoice(voiceHeld.source, true); });
  voiceState({state:'idle'});
}
form.addEventListener('submit', async event => {
  event.preventDefault();
  const text = input.value.trim();
  if (!online || !initialSnapshotReady || changingConversation || conversationUncertain || !text || (attachments && (!attachments.ready() || (sending && attachments.hasItems())))) return;
  const selectedAttachments = attachments ? attachments.items() : [];
  if (!selectedAttachments.length && Comic.navigateQuestions?.(text)) { input.value = ''; return; }
  const command = window.Conversations && window.Conversations.classify(text);
  if (command && !selectedAttachments.length) {
    if (!canChangeConversation()) return;
    input.value = '';
    if (command === 'new') await conversations.newConversation();
    else await conversations.open();
    return;
  }
  input.value = '';
  sending++;
  renderAll();
  controls();
  try {
    const id = await invoke('chat_send', {text, attachments: selectedAttachments.map(item => item.id)});
    if (attachments) attachments.clear();
    if (selectedAttachments.length) attachmentNames.set(id, selectedAttachments);
    ownIds.add(id);
    const turn = turns.get(id) || {id, status: 'pending'};
    turn.user = text; turn.own = true; turn.attachments = selectedAttachments;
    turns.set(id, turn);
    renderAll(id);
  } catch (error) {
    showError(error);
  } finally {
    sending--;
    renderAll();
    controls();
  }
});
input.addEventListener('keydown', event => {
  if (event.key === 'Enter' && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    form.requestSubmit();
  }
});
stop.addEventListener('click', async () => {
  const id = runningId;
  if (!id) return;
  stop.disabled = true;
  try {
    await invoke('chat_cancel', {chat_id: id, chatId: id});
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
  } else {
    invoke('presence', {active: false, foreground: true}).catch(() => {});
    if (document.activeElement === input) reportPresence(true);
    if (document.documentElement?.classList.contains('platform-mobile')) {
      void refreshConversation();
    }
  }
});
window.addEventListener('resize', () => Comic.relayout());
function upsert(value) {
  if (Number.isSafeInteger(value.version)) {
    if (value.version <= lastVersion) return null;
    if (lastVersion >= 0 && value.version > lastVersion + 1 && !Array.isArray(value.messages)) void refreshConversation();
    lastVersion = value.version;
  }
  let changed = false, matched = false;
  for (const message of value.messages || []) {
    if (typeof message.chat_id !== 'string' || !['user', 'assistant'].includes(message.role)) continue;
    let turn = turns.get(message.chat_id);
    if (!turn) { turn = {id: message.chat_id, own: ownIds.has(message.chat_id)}; turns.set(message.chat_id, turn); changed = true; }
    if (message.role === 'user') {
      if (turn.user !== message.text) changed = true;
      turn.user = message.text;
      turn.attachments = attachmentNames.get(message.chat_id) || message.attachments || turn.attachments;
    } else {
      if (message.local === true) { ownIds.add(message.chat_id); turn.own = true; }
      if (['queued', 'running', 'done'].includes(message.status)) {
        turn.status = message.status; turn.position = message.position;
        if (message.status === 'running') runningId = message.chat_id;
        else if (runningId === message.chat_id) runningId = null;
      }
      const error = (message.lines || []).filter(line => line.kind === 'error').map(line => line.text).join('\n');
      const text = [message.text, error].filter(Boolean).join('\n');
      if (turn.assistant !== text && message.chat_id !== value.chat_id) changed = true;
      turn.assistant = text;
      turn.origin = message.origin || turn.origin;
      if (!turn.asks && message.asks) turn.asks = registerAsks(message.asks);
      if (message.chat_id === value.chat_id) matched = true;
    }
  }
  if (typeof value.chat_id !== 'string') return {changed};
  let turn = turns.get(value.chat_id);
  if (!turn) { turn = {id: value.chat_id, own: ownIds.has(value.chat_id)}; turns.set(value.chat_id, turn); changed = true; }
  if (value.origin) turn.origin = value.origin;
  if (value.kind === 'queued') { changed ||= turn.status !== 'queued' || turn.position !== value.position; turn.status = 'queued'; turn.position = value.position; }
  else if (value.kind === 'started') { changed ||= turn.status !== 'running'; turn.status = 'running'; turn.position = null; turn.gestureText = false; turn.gestureTool = false; voicePending = false; runningId = value.chat_id; }
  else if (value.kind === 'tool') { turn.status = 'running'; turn.gestureTool = true; turn.gestureText = false; runningId = value.chat_id; changed = true; }
  else if (value.kind === 'delta') { changed ||= turn.status !== 'running' || turn.gestureTool || !turn.gestureText; turn.status = 'running'; turn.gestureTool = false; if (value.text) turn.gestureText = true; voicePending = false; runningId = value.chat_id; if (!matched) turn.assistant = (turn.assistant || '') + (value.text || ''); }
  else if (value.kind === 'final') {
    turn.assistant = value.aborted && !value.text ? 'Detenido' : value.text;
    turn.status = 'done'; if (runningId === value.chat_id) runningId = null;
    if (!turn.asks && value.asks) turn.asks = registerAsks(value.asks);
    changed = true;
  } else if (value.kind === 'error' || value.kind === 'cancelled') {
    voicePending = false; audioPlaying = false;
    turn.assistant = value.code === 'cancelled' || value.kind === 'cancelled' ? 'Detenido' : String(value.message);
    turn.status = 'done'; if (runningId === value.chat_id) runningId = null; changed = true;
  }
  return {turn, changed};
}
function latestVisibleTurn(all) {
  return all.filter(t => t.user || t.assistant || (t.asks && t.asks.length)).pop();
}
function renderAll(followUserId = null) {
  Comic.resetConversation();
  const all = [...turns.values()];
  const novaAttachments = assignReceived(all);
  const last = latestVisibleTurn(all);
  for (const t of all) {
    if (t.user) Comic.addHistory({who: 'user', attachments: t.attachments, text: t.own && t.status === 'queued' ? t.user + '\n⏳ en cola (' + t.position + ')' : t.user, ...(t.id === followUserId ? {followAfterLayout: true} : {})});
    if (t.assistant || (t.asks && t.asks.length)) {
      const asks = t.asks && t.asks.length ? {asks: t.asks, onAnswer: answerAsk} : {};
      if (t === last) Comic.setCurrent({text: t.assistant || '', attachments: novaAttachments.get(t) || [], streaming: t.status === 'running', ping: t.origin === 'push', ...asks});
      else Comic.addHistory({who: 'nova', text: t.assistant || '', attachments: novaAttachments.get(t) || [], ...asks});
    }
  }
  const running = turns.get(runningId);
  Comic.setState(window.AvatarGesture.gesture({pending:online && (sending > 0 || voicePending || all.some(t => t.own && t.status === 'pending')), running:online && !!runningId, text:running?.gestureText ?? !!running?.assistant, tool:running?.gestureTool, audio:online && audioPlaying}));
}
function chatEvent(value) {
  const result = upsert(value);
  if (!result) return;
  const {turn, changed} = result;
  if (turn && ['delta','final'].includes(value.kind)) turn.assistantAt = Date.now();
  const last = latestVisibleTurn([...turns.values()]);
  if (value.kind === 'delta' && turn === last && !changed) {
    Comic.setCurrent({text: turn.assistant, streaming: true, attachments: assignReceived([...turns.values()]).get(turn) || [], ping: turn.origin === 'push', ...(turn.asks && turn.asks.length ? {asks: turn.asks, onAnswer: answerAsk} : {})});
    Comic.setState('speaking');
  } else if (changed || value.kind === 'delta') renderAll();
  controls();
}
function registerAsks(asks) {
  const registered = Array.isArray(asks) ? asks.filter(ask => {
    if (!ask || typeof ask.node !== 'string' || typeof ask.session !== 'string' || typeof ask.question_id !== 'string' || !Number.isSafeInteger(ask.attention_id) || !Array.isArray(ask.options) || !ask.options.length || !ask.options.every(option => typeof option === 'string')) return false;
    const key = JSON.stringify([ask.node, ask.session, ask.question_id]);
    if (seenAsks.has(key) || resolvedAttention.has(ask.attention_id)) return false;
    seenAsks.add(key);
    asksByAttention.set(ask.attention_id, ask);
    return true;
  }) : [];
  void enrichAsks(registered);
  return registered;
}
function pushEvent(value) { chatEvent({...value, origin: 'push'}); }
function connection(value) {
  const wasOnline = online;
  online = value.state === 'Conectado';
  if (window.quietView) void window.quietView.then(view => view.setConnected(online));
  if (online && !wasOnline) void style.connected();
  else if (!online) style.offline();
  if (!online) quietOffline();
  connectionState = value.state;
  if (!online) { voicePending = false; audioPlaying = false; }
  if (initialSnapshotReady) renderAll();
  led.title = value.reason || '';
  led.dataset.state = online ? 'connected' : value.state === 'Conectando' ? 'connecting' : 'offline';
  controls();
  if (online && !document.hidden && document.activeElement === input) reportPresence(true);
}
function restoreMessages(messages) {
  turns.clear(); ownIds.clear(); runningId = null;
  let historySeq = 0;
  for (const message of messages) {
    if (message.role !== 'user' && message.role !== 'assistant') continue;
    const id = typeof message.chat_id === 'string' ? message.chat_id : 'h' + (++historySeq);
    upsert({messages: [{...message, chat_id: id}]});
  }
  renderAll();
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
  let filesRevision = 0;
  await listen('files-received-changed', event => { filesRevision++; receivedFiles = Array.isArray(event.payload) ? event.payload : []; if (initialSnapshotReady) renderAll(); });
  const fileRevision = filesRevision;
  void invoke('files_received').then(files => { if (fileRevision === filesRevision) { receivedFiles = Array.isArray(files) ? files : []; if (initialSnapshotReady) renderAll(); } }).catch(() => {});
  await listen('voice-state', event => voiceState(event.payload));
  await listen('chat-event', event => receive(chatEvent, event.payload));
  await listen('nova-push', event => receive(pushEvent, event.payload));
  await listen('attention-changed', event => attentionChanged(event.payload));
  await listen('conversation-sync', () => { void refreshConversation(); });
  await listen('pairing', event => { pairingEvents++; pairing(event.payload); });
  await listen('style-changed', event => style.changed(event.payload));
  await listen('quiet-changed', event => quietChanged(event.payload.snapshot));
  const quietBefore = quietRevision;
  void invoke('quiet_get').then(snapshot => {
    if (quietRevision === quietBefore) {
      quietSnapshot = snapshot;
      applyQuiet(online);
    }
  }).catch(() => {});
  void invoke('settings_get').then(settings => {
    quietKind = settings.platform === 'mobile' ? 'phone' : 'desktop';
    applyQuiet(online);
  }).catch(() => {});
  await listen('conn-state', event => { connectionEvents++; connection(event.payload); });
  const versions = [transcriptEvents, pairingEvents, connectionEvents];
  const snapshot = await invoke('bridge_snapshot');
  conversationUncertain = snapshot.conversation_uncertain === true;
  const versioned = Number.isSafeInteger(snapshot.transcript_version);
  currentConversationId = conversationIdOf(snapshot);
  if (snapshot.messages && (versioned || (versions[0] === 0 && transcriptEvents === 0))) restoreMessages(snapshot.messages);
  lastVersion = versioned ? snapshot.transcript_version : -1;
  loading = false;
  for (const [handler, payload] of pending) {
    if (!versioned || !Number.isSafeInteger(payload.version) || payload.version > snapshot.transcript_version) handler(payload);
  }
  if (versions[1] === pairingEvents && snapshot.pairing) pairing(snapshot.pairing);
  if (versions[2] === connectionEvents && snapshot['conn-state']) connection(snapshot['conn-state']);
  initialSnapshotReady = true;
  if (conversations?.setCurrentId) conversations.setCurrentId(currentConversationId);
  controls();
  if (syncRequested) void refreshConversation();
}
controls();
init().catch(error => { connection({state: 'Sin conexión', reason: String(error)}); });
