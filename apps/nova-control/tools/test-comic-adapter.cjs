// Run the adapter in a temporary Node process with DOM and Tauri stubs.
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const child = require('node:child_process');
if (!process.env.NOVA_ADAPTER_TEST_CHILD) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'nova-adapter-'));
  try {
    const script = path.join(dir, 'test.cjs');
    fs.copyFileSync(__filename, script);
    const result = child.spawnSync(process.execPath, [script, path.join(__dirname, '../dist/app.js')], {stdio: 'inherit', env: {...process.env, NOVA_ADAPTER_TEST_CHILD: '1'}});
    process.exitCode = result.status === null ? 1 : result.status;
  } finally { fs.rmSync(dir, {recursive: true, force: true}); }
} else {
  const assert = require('node:assert/strict');
  const vm = require('node:vm');
  class Element {
    constructor() { this.handlers = {}; this.dataset = {}; this.value = ''; this.hidden = false; this.disabled = false; this.textContent = ''; this.classList = {toggle() {}, add() {}, remove() {}}; }
    addEventListener(name, fn) { (this.handlers[name] ||= []).push(fn); }
    async fire(name, event = {}) { event.preventDefault ||= () => {}; for (const fn of this.handlers[name] || []) await fn(event); }
    setAttribute() {} replaceChildren() {} append() {} appendChild() {} focus() {}
    requestSubmit() { return this.fire('submit'); }
  }
  const ids = ['workspace','pairing','fingerprint','endpoint','chat-input','chat-send','chat-stop','chat-form','connection','theme','avatar','transcript','chat-error'];
  const els = Object.fromEntries(ids.map(id => [id, new Element()]));
  const toggle = new Element(); els.workspace.querySelector = () => toggle;
  const document = new Element(); document.getElementById = id => els[id]; document.querySelectorAll = () => [];
  document.createElement = () => new Element(); document.createElementNS = () => new Element(); document.body = new Element();
  const calls = [], events = {}, invocations = [];
  const Comic = Object.fromEntries(['init','addHistory','setCurrent','clearCurrent','resetConversation','setState','setTheme','relayout'].map(name => [name, (...args) => { if (name !== 'init') calls.push([name, ...args]); }]));
  const invoke = async (name, args) => { invocations.push([name,args]); if (name === 'bridge_snapshot') return {pairing:{active:false}, 'conn-state':{state:'Conectado'}, messages:[]}; if (name === 'chat_send') return 'chat-1'; };
  const window = new Element(); window.Comic = Comic; window.__TAURI__ = {core:{invoke},event:{listen:async (name, fn) => { events[name] = fn; }}};
  const localStorage = {getItem: () => null, setItem() {}};
  const context = {window, document, localStorage, setTimeout, clearTimeout, console};
  vm.runInNewContext(fs.readFileSync(process.argv[2], 'utf8'), context);
  const plain = value => JSON.parse(JSON.stringify(value));
  (async () => {
    await new Promise(resolve => setImmediate(resolve));
    calls.length = 0;
    els['chat-input'].value = ' Hola ';
    await els['chat-form'].fire('submit');
    for (const payload of [
      {chat_id:'chat-1',kind:'delta',text:'Hola'}, {chat_id:'chat-1',kind:'delta',text:' mundo'},
      {chat_id:'chat-1',kind:'final',text:'Hola mundo'},
    ]) events['chat-event']({payload: {...payload, messages: []}});
    for (const payload of [
      {chat_id:'push-1',kind:'delta',text:'Aviso'}, {chat_id:'push-1',kind:'delta',text:' nuevo'},
      {chat_id:'push-1',kind:'final',text:'Aviso nuevo'},
    ]) events['nova-push']({payload: {...payload, messages: []}});
    assert(calls.some(([name,arg]) => name === 'addHistory' && arg.text === 'Hola' && arg.followAfterLayout === true));
    assert(calls.some(([name,arg]) => name === 'setCurrent' && arg.text === 'Hola mundo' && !arg.streaming));
    assert(calls.some(([name,arg]) => name === 'setCurrent' && arg.text === 'Aviso nuevo' && arg.ping && !arg.streaming));
    assert(invocations.some(([name,args]) => name === 'chat_send' && args.text === 'Hola'));
    calls.length = 0;
    els['chat-input'].value = '   ';
    await els['chat-form'].fire('submit');
    assert.deepEqual(calls, [], 'empty submission must do nothing');
    let prevented = false;
    await els['chat-input'].fire('keydown', {key:'Enter', shiftKey:true, preventDefault() { prevented = true; }});
    await els['chat-input'].fire('keydown', {key:'Enter', isComposing:true, preventDefault() { prevented = true; }});
    assert.equal(prevented, false, 'newline and IME must not send');
    els['chat-input'].value = 'otra';
    await els['chat-form'].fire('submit');
    assert(calls.some(([name,arg]) => name === 'addHistory' && arg.text === 'otra'));
    calls.length = 0;
    events['chat-event']({payload:{chat_id:'other',kind:'delta',text:'remote',messages:[]}});
    assert(calls.some(([name,arg]) => name === 'setCurrent' && arg.text === 'remote'));
    await els['chat-stop'].fire('click');
    assert(invocations.some(([name,args]) => name === 'chat_cancel' && args.chat_id === 'other' && args.chatId === 'other'));
    events['chat-event']({payload:{chat_id:'other',kind:'error',code:'cancelled',message:'cancelled',messages:[]}});
    assert(calls.some(([name,arg]) => name === 'setCurrent' && arg.text === 'Detenido' && !arg.streaming));
    document.hidden = true;
    await document.fire('visibilitychange');
    assert(invocations.some(([name,args]) => name === 'presence' && args.active === false));
    console.log('adapter sequence and preservation: 2 passed');
  })().catch(error => { console.error(error); process.exitCode = 1; });
}
