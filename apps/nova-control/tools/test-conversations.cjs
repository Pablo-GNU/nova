const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
class Element {
  constructor() { this.handlers = {}; this.children = []; this.hidden = false; this.disabled = false; this.textContent = ''; this.value = ''; this.dataset = {}; }
  addEventListener(name, fn) { this.handlers[name] = fn; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  setAttribute() {}
  focus() { document.activeElement = this; }
  contains(el) { return this === el || this.children.some(child => child.contains(el)); }
}
const ids = ['conversation-open','conversation-new','conversation-dialog','conversation-close','conversation-status','conversation-items','conversation-prev','conversation-next','conversation-page'];
const els = Object.fromEntries(ids.map(id => [id, new Element()]));
const document = {activeElement: null, getElementById: id => els[id], createElement: () => new Element()};
const window = {};
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/conversations.js'), 'utf8'), {window, document, Date, String, Array, Promise});
const {classify, create, errorMessage} = window.Conversations;
const html = fs.readFileSync(require('node:path').join(__dirname, '../dist/index.html'), 'utf8');
const css = fs.readFileSync(require('node:path').join(__dirname, '../dist/app.css'), 'utf8');
assert.match(html, /class="conversation-panel comic-panel"/);
assert.match(html, /id="conversation-title" class="comic-title"/);
assert.match(html, /id="conversation-status" class="conversation-caption"/);
assert.match(css, /\.comic-panel\s*\{[^}]*box-shadow:/);
assert.match(css, /\.conversation-panel button[^}]*box-shadow:/);
assert.match(css, /\.conversation-item[^}]*border:/);
assert.match(css, /\.conversation-caption/);
assert.equal(errorMessage('core error "unsupported": unsupported').message, 'El núcleo de Nova necesita actualizarse para gestionar conversaciones.');
assert.equal(errorMessage('core error "offline": disconnected').message, 'Nova no está conectado ahora mismo.');
assert.equal(errorMessage('offline').message, 'Nova no está conectado ahora mismo.');
assert.match(errorMessage('request timed out').message, /intént/i);
assert.match(errorMessage('core error "busy": busy').message, /intént/i);
assert.match(errorMessage('core error "timeout": timeout').message, /intént/i);
assert.equal(errorMessage('core error "other": private detail').code, 'other');
assert.equal(classify('/new'), 'new');
assert.equal(classify('Quiero iniciar una conversación nueva'), 'new');
assert.equal(classify('Quiero retomar otra conversación'), 'list');
assert.deepEqual([
  classify('Quiero evitar una conversación nueva'),
  classify('¿Puedes resumir mis conversaciones?'),
  classify('Puedes resumir mis conversaciones'),
  classify('Quiero retomar otra'),
], [null, null, null, 'list']);
assert.equal(classify('¿Cómo iniciar una conversación nueva en inglés?'), null);
assert.equal(classify('hablamos de otra conversación'), null);
(async () => {
  assert.equal(classify('¿Puedes mostrar otra?'), null);
  assert.equal(classify('quiero retomar otra'), 'list');
})().catch(error => { console.error(error); process.exitCode = 1; });
(async () => {
  const calls = [], applied = [];
  let rejectNew = true, rejectList = false, release;
  const invoke = async (name, args) => {
    calls.push([name, args]);
    if (name === 'conversation_list') { if (rejectList) throw Error('sin red'); return args.cursor === null ? {items:[{id:'a',title:'<script>',updated_at:0}],next_cursor:'next'} : {items:[],next_cursor:null}; }
    if (name === 'conversation_new' && rejectNew) throw Error('falló');
    if (name === 'conversation_switch') return await new Promise(resolve => { release = resolve; });
    return {id:'new',messages:[],transcript_version:1};
  };
  const picker = create({invoke, canChange: () => true, mutate: async (name, args) => {const result = await invoke(name,args); applied.push(result);}});
  await picker.open();
  assert.equal(calls[0][0], 'conversation_list'); assert.equal(calls[0][1].cursor, null);
  assert.equal(els['conversation-items'].children[0].children[0].textContent, '<script>');
  await els['conversation-next'].handlers.click(); assert.equal(calls[1][1].cursor, 'next');
  assert.match(els['conversation-status'].textContent, /No hay/);
  await els['conversation-prev'].handlers.click(); assert.equal(calls[2][1].cursor, null);
  await picker.newConversation(); assert.equal(applied.length, 0); assert.match(els['conversation-status'].textContent, /No se pudo/); assert.match(els['conversation-status'].title, /falló/);
  const pending = els['conversation-items'].children[0].handlers.click();
  await els['conversation-items'].children[0].handlers.click();
  assert.equal(calls.filter(([name]) => name === 'conversation_switch').length, 1);
  release({id:'a',messages:[],transcript_version:2}); await pending;
  assert.equal(applied.length,1); assert.equal(els['conversation-dialog'].hidden,true);
  await picker.open(); assert.equal(els['conversation-items'].children[0].children[2].textContent, 'Actual');
  picker.setCurrentId(null); assert.equal(els['conversation-items'].children[0].children.length, 2);
  picker.setCurrentId('a'); assert.equal(els['conversation-items'].children[0].children[2].textContent, 'Actual');
  rejectNew = false; await picker.newConversation(); assert.equal(applied.length,2);
  rejectList = true; await picker.open(); assert.match(els['conversation-status'].textContent,/No se pudo/); assert.match(els['conversation-status'].title,/sin red/);
  assert.equal(document.activeElement, els['conversation-close']);
  console.log('conversation picker: 16 assertions passed');
})().catch(error => { console.error(error); process.exitCode = 1; });

(async () => {
  const nodes = Object.fromEntries(['workspace','pairing','fingerprint','endpoint','chat-input','chat-send','chat-stop','chat-form','connection'].map(id => [id, new Element()]));
  for (const node of Object.values(nodes)) { node.classList = {toggle(){},add(){},remove(){}}; node.querySelector = () => new Element(); }
  const doc = new Element(); doc.getElementById = id => nodes[id];
  const calls = [], events = {}, invokes = [];
  const comic = Object.fromEntries(['init','addHistory','setCurrent','clearCurrent','resetConversation','setState','setTheme','relayout','refreshAsks'].map(name => [name, (...args) => calls.push([name,...args])]));
  let config, resolveSwitch, rejectSwitch, resolveSend, snapshotVersion = 1, snapshotMessages = [{role:'assistant',text:'anterior'}], startupUncertain = false;
  const win = new Element(); win.SharedStyle=require('../dist/shared-style.js'); win.AvatarGesture=require('../dist/avatar-gesture.js'); win.Comic = comic;
  win.Conversations = {classify, create(options) { config = options; return {update(){},open(){},newConversation(){return options.mutate('conversation_new');}}; }};
  win.__TAURI__ = {core:{invoke: async (name,args) => { invokes.push([name,args]); if (name === 'bridge_snapshot') return {conversation_uncertain:startupUncertain,transcript_version:snapshotVersion,messages:snapshotMessages,pairing:{active:false},'conn-state':{state:'Conectado'}}; if (name === 'chat_send') return await new Promise(resolve => {resolveSend=resolve;}); if (name === 'conversation_new' || name === 'conversation_switch') return await new Promise((resolve,reject) => {resolveSwitch=resolve;rejectSwitch=reject;}); }},event:{listen:async(name,fn)=>{events[name]=fn;}}};
  vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/app.js'),'utf8'), {window:win,document:doc,localStorage:{getItem(){}},setTimeout,clearTimeout,console});
  await new Promise(r=>setImmediate(r));
  nodes['chat-input'].value = '/new';
  const pending = nodes['chat-form'].handlers.submit({preventDefault(){}});
  assert.equal(invokes.filter(([name])=>name==='chat_send').length,0);
  events['nova-push']({payload:{version:1,chat_id:'g',kind:'final',text:'cubierto'}});
  events['nova-push']({payload:{version:2,chat_id:'omitted',kind:'final',text:'omitido'}});
  events['nova-push']({payload:{version:3,chat_id:'collision',kind:'final',text:'igual'}});
  events['nova-push']({payload:{version:4,chat_id:'h',kind:'final',text:'posterior'}});
  resolveSwitch({id:'new',messages:[{role:'user',origin:'chat',text:'pregunta elegida'},{role:'assistant',origin:'chat',chat_id:'collision',text:'respuesta elegida'},{role:'assistant',origin:'push',chat_id:'g',text:'pendiente',asks:[{node:'n',session:'s',question_id:'q',attention_id:4,options:['sí']}]}],transcript_version:3});
  await pending;
  assert(calls.some(([name])=>name==='resetConversation'));
  assert(calls.some(([name,arg])=>name==='setCurrent'&&arg.text==='pendiente'&&arg.asks.length===1));
  assert(!calls.some(([name,arg])=>name==='setCurrent'&&arg.text==='cubierto'));
  assert(calls.some(([name,arg])=>name==='setCurrent'&&arg.text==='omitido'));
  assert(calls.some(([name,arg])=>(name==='setCurrent'||name==='addHistory')&&arg.text==='igual'));
  assert(calls.some(([name,arg])=>name==='addHistory'&&arg.text==='pregunta elegida'));
  assert(calls.some(([name,arg])=>name==='addHistory'&&arg.text==='respuesta elegida'));
  assert(calls.some(([name,arg])=>name==='setCurrent'&&arg.text==='posterior'));
  const before = calls.filter(([name])=>name==='resetConversation').length;
  const failed = config.mutate('conversation_switch',{id:'x'});
  events['nova-push']({payload:{version:5,chat_id:'i',kind:'final',text:'durante fallo'}});
  rejectSwitch(Error('falló')); await assert.rejects(failed,/falló/);
  assert.equal(calls.filter(([name])=>name==='resetConversation').length,before + 1, 'replayed event redraws retained conversation');
  assert(calls.some(([name,arg])=>name==='setCurrent'&&arg.text==='durante fallo'));
  assert.equal(nodes['chat-input'].disabled,true); assert.equal(nodes['chat-send'].disabled,true);
  assert.match(nodes.connection.textContent,/conversación.*(Nueva|Retomar)/i); assert.equal(config.canChange(),true);
  events['conn-state']({payload:{state:'Sin conexión'}}); events['conn-state']({payload:{state:'Conectado'}});
  assert.equal(nodes['chat-input'].disabled,true);
  nodes['chat-input'].value = 'no enviar'; await nodes['chat-form'].handlers.submit({preventDefault(){}});
  assert.equal(invokes.filter(([name])=>name==='chat_send').length,0);
  const recovery = config.mutate('conversation_new'); resolveSwitch({id:'recovered',messages:[],transcript_version:6}); await recovery;
  assert.equal(nodes['chat-input'].disabled,false);
  nodes['chat-input'].value = '¿Puedes mostrar otra?';
  const sending = nodes['chat-form'].handlers.submit({preventDefault(){}});
  assert(invokes.some(([name,args])=>name==='chat_send'&&args.text==='¿Puedes mostrar otra?'));
  assert.equal(config.canChange(),false, 'pending send blocks conversation changes');
  resolveSend('42'); await sending;
  assert.equal(config.canChange(),false, 'accepted pending turn blocks conversation changes');
  events['chat-event']({payload:{version:7,chat_id:'42',kind:'final',text:'listo'}});
  assert.equal(config.canChange(),true);
  snapshotVersion = 8;
  snapshotMessages = [{role:'user',chat_id:'43',text:'cola'},{role:'assistant',chat_id:'43',text:'',status:'queued',position:2,local:true}];
  events['conversation-sync']({payload:{}}); await new Promise(r=>setImmediate(r));
  assert.equal(config.canChange(),false, 'restored own queue blocks conversation changes');
  assert(calls.some(([name,arg])=>name==='addHistory' && arg.text==='cola\n⏳ en cola (2)'));
  snapshotMessages = [{role:'assistant',chat_id:'44',text:'parcial',status:'running',local:true}];
  events['conversation-sync']({payload:{}}); await new Promise(r=>setImmediate(r));
  assert.equal(nodes['chat-stop'].hidden,false); assert.equal(config.canChange(),false);
  snapshotMessages = [];
  startupUncertain = true;
  vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/app.js'),'utf8'), {window:win,document:doc,localStorage:{getItem(){}},setTimeout,clearTimeout,console});
  await new Promise(r=>setImmediate(r));
  assert.equal(nodes['chat-input'].disabled,true); assert.equal(nodes['chat-send'].disabled,true); assert.equal(config.canChange(),true);
  const failedNew = config.mutate('conversation_new'); rejectSwitch(Error('ambiguo')); await assert.rejects(failedNew,/ambiguo/);
  assert.equal(nodes['chat-input'].disabled,true);
  const select = config.mutate('conversation_switch',{id:'x'}); resolveSwitch({id:'x',messages:[],transcript_version:7}); await select;
  assert.equal(nodes['chat-input'].disabled,false);
  console.log('conversation mutation, uncertainty and event isolation passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
