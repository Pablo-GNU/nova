const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
class Element {
  constructor() { this.handlers = {}; this.dataset = {}; this.value = ''; this.classList = {toggle(){},add(){},remove(){}}; }
  addEventListener(name, fn) { (this.handlers[name] ||= []).push(fn); }
  async fire(name, event = {}) { event.preventDefault ||= () => {}; for (const fn of this.handlers[name] || []) await fn(event); }
  querySelector() { return new Element(); } setAttribute() {} replaceChildren() {} append() {} focus() {}
}
const ids = ['workspace','pairing','fingerprint','endpoint','chat-input','chat-send','chat-stop','chat-form','connection'];
const els = Object.fromEntries(ids.map(id => [id, new Element()]));
const document = new Element(); document.getElementById = id => els[id]; document.createElement = () => new Element(); document.createElementNS = () => new Element();
const calls = [], events = {}, invocations = [];
const Comic = Object.fromEntries(['init','addHistory','setCurrent','clearCurrent','resetConversation','setState','setTheme','relayout','refreshAsks'].map(name => [name, (...args) => calls.push([name,...args])]));
let rejectAnswer, resolveAnswer, rejectResolve, resolveResolve;
const invoke = (name, args) => { invocations.push([name,args]); if (name === 'bridge_snapshot') return Promise.resolve({pairing:{active:false},'conn-state':{state:'Conectado'},messages:[]}); if (name === 'answer_ask') return new Promise((resolve,reject) => { resolveAnswer=resolve; rejectAnswer=reject; }); if (name === 'resolve_ask') return new Promise((resolve,reject) => { resolveResolve=resolve; rejectResolve=reject; }); return Promise.resolve(); };
const window = new Element(); window.SharedStyle=require('../dist/shared-style.js'); window.AvatarGesture=require('../dist/avatar-gesture.js'); window.Comic = Comic; window.__TAURI__ = {core:{invoke},event:{listen:async (name,fn) => { events[name]=fn; }}};
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/app.js'),'utf8'), {window,document,localStorage:{getItem(){},setItem(){}},setTimeout,clearTimeout,console});
(async () => {
  await new Promise(resolve => setImmediate(resolve));
  const ask = {node:'desk',session:'s',question_id:'q',title:'Elige',options:['perro','gato'],attention_id:4};
  events['nova-push']({payload:{chat_id:'p1',kind:'final',text:'¿perro o gato?',asks:[ask]}});
  events['nova-push']({payload:{chat_id:'p2',kind:'final',text:'Otro ping'}});
  const archived = calls.find(([name,arg]) => name === 'addHistory' && arg.text === '¿perro o gato?');
  assert.equal(archived[1].asks[0].question_id,'q','archive retains the actionable question');
  const pending = archived[1].onAnswer(ask, 'gato');
  archived[1].onAnswer(ask, 'perro');
  assert.equal(invocations.filter(([name]) => name === 'answer_ask').length,1,'in-flight answer is not duplicated');
  rejectAnswer('offline'); await pending;
  const retry = archived[1].onAnswer(ask, 'gato');
  assert.equal(invocations.filter(([name]) => name === 'answer_ask').length,2,'failed answers remain retryable');
  resolveAnswer(); await new Promise(resolve => setImmediate(resolve));
  assert(calls.some(([name,arg]) => name === 'addHistory' && arg.who === 'user' && arg.text === 'gato'),'successful choice is shown');
  rejectResolve('offline'); await retry;
  const retryResolution = archived[1].onAnswer(ask, 'gato');
  assert.equal(invocations.filter(([name]) => name === 'answer_ask').length,2,'resolution retry must not answer twice');
  resolveResolve(); await retryResolution;
  archived[1].onAnswer(ask, 'gato');
  assert.equal(invocations.filter(([name]) => name === 'answer_ask').length,2,'successful answer cannot be duplicated');
  assert.deepEqual(JSON.parse(JSON.stringify(invocations.find(([name]) => name === 'answer_ask')[1])), {node:'desk',session:'s',questionId:'q',attentionId:4,value:'gato'});
  assert.equal(invocations.filter(([name]) => name === 'resolve_ask').length,2);
  Comic.navigateQuestions = text => text === 'Siguiente';
  const beforeCalls = calls.length, beforeSends = invocations.filter(([name]) => name === 'chat_send').length;
  els['chat-input'].value = 'Siguiente'; await els['chat-form'].fire('submit');
  assert.equal(els['chat-input'].value, '');
  assert.equal(invocations.filter(([name]) => name === 'chat_send').length, beforeSends);
  assert.equal(calls.length, beforeCalls, 'navigation does not add history or change chat');
  els['chat-input'].value = 'Hola'; await els['chat-form'].fire('submit');
  assert.equal(els['chat-input'].value, '');
  assert.equal(invocations.filter(([name]) => name === 'chat_send').length, beforeSends + 1);
  assert.equal(invocations.find(([name]) => name === 'chat_send')[1].text, 'Hola');
  assert(calls.some(([name,arg]) => name === 'addHistory' && arg.who === 'user' && arg.text === 'Hola'));
  console.log('actionable asks and navigation submit passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
