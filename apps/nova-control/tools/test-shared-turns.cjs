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
  const window = new Element(); window.SharedStyle=require('../dist/shared-style.js'); window.AvatarGesture=require('../dist/avatar-gesture.js'); window.Comic = comic;
  window.__TAURI__ = {core:{invoke:async (name,args) => { calls.push([name,args]); if (name === 'bridge_snapshot') return snapshot; if (name === 'chat_send') return String(calls.filter(([n]) => n === 'chat_send').length); }},event:{listen:async(name,fn)=>{events[name]=fn;}}};
  vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/app.js'),'utf8'), {window,document,localStorage:{getItem(){}},setTimeout,clearTimeout,console});
  await new Promise(resolve => setImmediate(resolve));
  const send = async text => { nodes['chat-input'].value = text; await nodes['chat-form'].handlers.submit({preventDefault(){}}); };
  document.documentElement = {classList:{contains: name => name === 'platform-mobile'}};
  document.hidden = true;
  const beforeResume = calls.length;
  document.handlers.visibilitychange();
  assert.equal(calls.slice(beforeResume).filter(([name]) => name === 'bridge_snapshot').length, 0);
  snapshot = {transcript_version:0,messages:[{role:'assistant',origin:'history',text:'resumed'}]};
  document.hidden = false;
  document.handlers.visibilitychange();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls.slice(beforeResume).filter(([name]) => name === 'bridge_snapshot').length, 1);
  assert(renders.some(([name,arg]) => name === 'setCurrent' && arg.text === 'resumed'));
  snapshot = {transcript_version:0,messages:[]};
  await send('uno');
  events['chat-event']({payload:{kind:'started',chat_id:'1',version:1,messages:[{role:'user',chat_id:'1',text:'uno'}]}});
  events['chat-event']({payload:{kind:'delta',chat_id:'1',version:2,text:'hola',messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'}]}});
  events['chat-event']({payload:{kind:'delta',chat_id:'1',version:3,text:' mundo'}});
  assert(renders.some(([name,arg])=>name==='setCurrent' && arg.text==='hola mundo'), 'delta without messages appends');
  snapshot = {transcript_version:5,messages:[{role:'assistant',chat_id:'1',text:'recovered'}]};
  const snapshotsBeforeGap = calls.filter(([name])=>name==='bridge_snapshot').length;
  events['chat-event']({payload:{kind:'delta',chat_id:'1',version:5,text:'!'}});
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(calls.filter(([name])=>name==='bridge_snapshot').length,snapshotsBeforeGap+1, 'version gap refreshes');
  // Continue the existing sequence with a fresh version baseline.
  events['chat-event']({payload:{kind:'started',chat_id:'1',version:6,messages:[]}});
  assert.equal(nodes['chat-input'].disabled, false, 'input remains enabled during streaming');
  // A local submit moves the preceding answer to history immediately.
  events['chat-event']({payload:{kind:'delta',chat_id:'1',version:7,text:'hola',messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'}]}});
  const view = () => {
    const reset = renders.map(([name]) => name).lastIndexOf('resetConversation');
    return renders.slice(reset + 1).filter(([name]) => name === 'addHistory' || name === 'setCurrent').map(([name, arg]) => [name, arg.who || '', arg.text]);
  };
  await send('dos');
  assert.deepEqual(view(), [['addHistory','user','uno'],['addHistory','nova','hola'],['addHistory','user','dos']], 'local submit leaves the bubble empty in chronological order');
  events['chat-event']({payload:{kind:'delta',chat_id:'1',version:8,text:' mundo'}});
  assert.deepEqual(view(), [['addHistory','user','uno'],['addHistory','nova','hola mundo'],['addHistory','user','dos']], 'late delta updates history without reclaiming the bubble');
  events['chat-event']({payload:{kind:'final',chat_id:'1',version:9,text:'hola mundo'}});
  assert.deepEqual(view(), [['addHistory','user','uno'],['addHistory','nova','hola mundo'],['addHistory','user','dos']], 'late final does not duplicate or reclaim the bubble');
  events['chat-event']({payload:{kind:'started',chat_id:'1',version:10}});
  assert.equal(calls.filter(([name])=>name==='chat_send').length,2, 'second turn is sent while streaming');
  events['chat-event']({payload:{kind:'queued',chat_id:'2',version:11,position:1,messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'},{role:'user',chat_id:'2',text:'dos'}]}});
  assert(renders.some(([,arg])=>arg && typeof arg.text === 'string' && arg.text.includes('en cola (1)')), 'queued caption shown');
  assert.deepEqual(view(), [['addHistory','user','uno'],['addHistory','nova','hola'],['addHistory','user','dos\n⏳ en cola (1)']], 'queue retains chronological history and empty bubble');
  events['chat-event']({payload:{kind:'user',chat_id:'remote',version:12,messages:[{role:'user',chat_id:'remote',text:'remoto'}]}});
  assert(renders.some(([,arg])=>arg && arg.text === 'remoto'), 'remote user turn shown');
  assert.deepEqual(view().slice(-1), [['addHistory','user','remoto']], 'new remote or voice user leaves bubble empty');
  await nodes['chat-stop'].handlers.click();
  assert(calls.some(([name,args])=>name==='chat_cancel' && args.chat_id==='1'), 'running turn is cancelled');
  events['chat-event']({payload:{kind:'final',chat_id:'1',version:13,text:'hola',messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'},{role:'user',chat_id:'2',text:'dos'}]}});
  const start = renders.length;
  events['chat-event']({payload:{kind:'started',chat_id:'2',version:14,messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'hola'},{role:'user',chat_id:'2',text:'dos'}]}});
  assert(!renders.slice(start).some(([,arg])=>arg && typeof arg.text === 'string' && arg.text.includes('en cola (1)')), 'caption cleared on start');
  events['chat-event']({payload:{kind:'started',chat_id:'remote',version:15,messages:[{role:'user',chat_id:'remote',text:'remoto'}]}});
  await nodes['chat-stop'].handlers.click();
  assert(calls.some(([name,args])=>name==='chat_cancel' && args.chat_id==='remote'), 'remote running turn is cancelled');
  snapshot = {transcript_version:16,conversation_id:'new',messages:[{role:'assistant',origin:'history',text:'synced'}]};
  events['conversation-sync']({payload:{version:8}});
  await new Promise(resolve => setImmediate(resolve));
  assert(renders.some(([name,arg])=>name==='setCurrent' && arg.text==='synced'), 'remote change refreshes main window');
  snapshot = {transcript_version:17,messages:[{role:'user',chat_id:'s1',text:'primero'},{role:'assistant',chat_id:'s1',text:'respuesta'},{role:'user',chat_id:'s2',text:'voz'}]};
  events['conversation-sync']({payload:{version:9}});
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(view(), [['addHistory','user','primero'],['addHistory','nova','respuesta'],['addHistory','user','voz']], 'snapshot with newer user leaves bubble empty');
  events['chat-event']({payload:{kind:'delta',chat_id:'s2',version:18,text:'nueva'}});
  assert.deepEqual(view(), [['addHistory','user','primero'],['addHistory','nova','respuesta'],['addHistory','user','voz'],['setCurrent','','nueva']], 'newest answer occupies bubble');
  console.log('shared turns, queued input and remote cancellation passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
