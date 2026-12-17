const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
class Element {
  constructor() { this.handlers = {}; this.hidden = false; this.disabled = false; this.value = ''; this.dataset = {}; this.classList = {toggle(){},add(){},remove(){}}; }
  addEventListener(name, fn) { this.handlers[name] = fn; }
  querySelector() { return new Element(); }
  setAttribute() {}
  replaceChildren() {}
}
(async () => {
  const nodes = Object.fromEntries(['workspace','pairing','fingerprint','endpoint','chat-input','chat-send','chat-stop','chat-form','connection'].map(id => [id, new Element()]));
  const document = new Element(); document.getElementById = id => nodes[id];
  const calls = [], events = {}, renders = []; let snapshot = {transcript_version:0,messages:[],pairing:{active:false},'conn-state':{state:'Conectado'}};
  const comic = Object.fromEntries(['init','addHistory','setCurrent','clearCurrent','resetConversation','setState','setTheme','relayout','refreshAsks'].map(name => [name, (...args) => renders.push([name,...args])]));
  const window = new Element(); window.Comic = comic;
  window.__TAURI__ = {core:{invoke:async (name,args) => { calls.push([name,args]); if (name === 'bridge_snapshot') return snapshot; if (name === 'chat_send') return String(calls.filter(([n]) => n === 'chat_send').length); }},event:{listen:async(name,fn)=>{events[name]=fn;}}};
  vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/app.js'),'utf8'), {window,document,localStorage:{getItem(){}},setTimeout,clearTimeout,console});
  await new Promise(resolve => setImmediate(resolve));
  const send = async text => { nodes['chat-input'].value = text; await nodes['chat-form'].handlers.submit({preventDefault(){}}); };
  await send('uno');
  events['chat-event']({payload:{kind:'started',chat_id:'1',version:1,messages:[{role:'user',chat_id:'1',text:'uno'}]}});
  events['chat-event']({payload:{kind:'delta',chat_id:'1',version:2,text:'hola',messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'}]}});
  assert.equal(nodes['chat-input'].disabled, false, 'input remains enabled during streaming');
  await send('dos');
  assert.equal(calls.filter(([name])=>name==='chat_send').length,2, 'second turn is sent while streaming');
  events['chat-event']({payload:{kind:'queued',chat_id:'2',version:3,position:1,messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'},{role:'user',chat_id:'2',text:'dos'}]}});
  assert(renders.some(([,arg])=>arg && typeof arg.text === 'string' && arg.text.includes('en cola (1)')), 'queued caption shown');
  events['chat-event']({payload:{kind:'user',chat_id:'remote',version:4,messages:[{role:'user',chat_id:'remote',text:'remoto'}]}});
  assert(renders.some(([,arg])=>arg && arg.text === 'remoto'), 'remote user turn shown');
  await nodes['chat-stop'].handlers.click();
  assert(calls.some(([name,args])=>name==='chat_cancel' && args.chat_id==='1'), 'running turn is cancelled');
  events['chat-event']({payload:{kind:'final',chat_id:'1',version:5,text:'hola',messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'},{role:'user',chat_id:'2',text:'dos'}]}});
  const start = renders.length;
  events['chat-event']({payload:{kind:'started',chat_id:'2',version:6,messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'},{role:'user',chat_id:'2',text:'dos'}]}});
  assert(!renders.slice(start).some(([,arg])=>arg && typeof arg.text === 'string' && arg.text.includes('en cola (1)')), 'caption cleared on start');
  events['chat-event']({payload:{kind:'started',chat_id:'remote',version:7,messages:[{role:'user',chat_id:'remote',text:'remoto'}]}});
  await nodes['chat-stop'].handlers.click();
  assert(calls.some(([name,args])=>name==='chat_cancel' && args.chat_id==='remote'), 'remote running turn is cancelled');
  snapshot = {transcript_version:8,conversation_id:'new',messages:[{role:'assistant',origin:'history',text:'synced'}]};
  events['conversation-sync']({payload:{version:8}});
  await new Promise(resolve => setImmediate(resolve));
  assert(renders.some(([name,arg])=>name==='setCurrent' && arg.text==='synced'), 'remote change refreshes main window');
  console.log('shared turns, queued input and remote cancellation passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
