const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
class Element {
  constructor() { this.children = []; this.handlers = {}; this.textContent = ''; this.disabled = false; this.dataset = {}; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children = nodes; }
  addEventListener(name, fn) { this.handlers[name] = fn; }
  setAttribute() {}
  querySelector() { return new Element(); }
  get classList() { return {toggle(){},add(){},remove(){}}; }
}
const button = new Element(), chips = new Element(), status = new Element();
const nodes = {'chat-attach':button, 'chat-attachments':chips, 'chat-attach-status':status};
const events = {}, calls = [], pending = [], previews = [];
let selected = [];
const missingPaths = new Set();
const tauri = {event:{listen:async (name, fn) => {events[name] = fn;}}, core:{invoke:(name, args) => {if (name === 'files_pick') return Promise.resolve(selected); calls.push([name,args]); if (name === 'attachment_preview' && missingPaths.has(args.path)) return Promise.reject(Error('file missing')); if (name === 'attachment_preview' && args.path.startsWith('/')) return Promise.resolve(args.path); return new Promise((resolve,reject) => (name === 'attachment_preview' ? previews : pending).push({resolve,reject,args}));}}};
const stored = new Map(), opened = [], outgoing = [];
const localStorage = {getItem:key=>stored.get(key) || null, setItem:(key,value)=>stored.set(key,value)};
tauri.core.convertFileSrc = path => 'asset:'+path;
const window = {fileKind:require('../dist/file-kind.js'), __TAURI__:tauri, localStorage, filesView:Promise.resolve({openViewer:file=>opened.push(file),recordOutgoing:file=>outgoing.push(file)}), crypto:{randomUUID:(() => {let n=0; return () => 'upload-'+(++n);})()}};
const document = {getElementById:id => nodes[id], createElement:() => new Element()};
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname, '../dist/attachments.js'), 'utf8'), {window,document,Promise,Array,String,Math});
(async () => {
  const view = window.Attachments.create({conversation:()=>'conv', changed:()=>{}});
  view.setEnabled(true); await Promise.resolve();
  selected = [{token:'one',name:'uno.pdf',size:1},{token:'two',name:'dos.png',size:2}];
  await button.handlers.click();
  assert.equal(chips.children.length,2); assert.equal(chips.children[0].children[0].textContent,'uno.pdf');
  assert.equal(calls[0][0],'file_send'); assert.equal(calls[0][1].token,'one'); assert.equal(calls[0][1].path,undefined); assert.equal(calls[0][1].toKind,'core'); assert.equal(calls[0][1].conversation,'conv');
  events['file-progress']({payload:{upload_id:calls[0][1].uploadId,sent:25,total:100}});
  assert.equal(chips.children[0].children[1].value,25);
  assert.equal(view.ready(),false);
  chips.children[1].children[2].handlers.click(); assert.equal(chips.children.length,1);
  pending[1].resolve('removed'); pending[0].resolve({transfer_id:'transfer-1',local_path:null}); await new Promise(r=>setImmediate(r));
  assert.equal(view.ready(),true); assert.deepEqual(Array.from(view.items(), x=>x.id),['transfer-1']);
  selected = ['a','b','c','d'].map(name=>({token:name,name,size:1})); await button.handlers.click();
  assert.equal(chips.children.length,4); assert.match(status.textContent,/4/);
  pending[2].reject(Error('file must be regular and at most 100 MiB')); pending[3].reject(Error('sin red')); pending[4].resolve('ok'); await new Promise(r=>setImmediate(r));
  assert.equal(chips.children[1].children[3].textContent,'El archivo supera 100 MB');
  assert.match(chips.children[2].children[3].textContent,/sin red/); assert.equal(view.ready(),false);
  view.clear(); assert.equal(chips.children.length,0); assert.equal(view.ready(),true);
  selected = [{token:'image',name:'foto.png',size:2}]; await button.handlers.click();
  pending[5].resolve({transfer_id:'image-id',local_path:'/files/enviados/image-id-foto.png'}); await new Promise(r=>setImmediate(r));
  const items = view.items(); assert.equal(items[0].id,'image-id'); assert.equal(items[0].local_path,'/files/enviados/image-id-foto.png');
  const recorded=outgoing.find(file=>file.transfer_id==='image-id'); assert.equal(recorded.size,2); assert.equal(recorded.conversation,'conv'); assert.equal(recorded.to.kind,'core'); assert(recorded.created_at > 0);
  const savedImage=JSON.parse(stored.get('nova-sent-images')).find(file=>file.id==='image-id'); assert.equal(savedImage.size,2); assert.equal(savedImage.conversation,'conv');
  const message = new Element(); window.Attachments.renderMessage(message, '', items);
  const image = message.children[0].children[0].children[0]; assert.equal(image.src,'asset:/files/enviados/image-id-foto.png');
  image.handlers.load(); assert(calls.some(([name,args])=>name==='attachment_preview' && args.path==='/files/enviados/image-id-foto.png'));
  message.children[0].children[0].handlers.click(); await new Promise(r=>setImmediate(r)); assert.equal(opened[0].path,'/files/enviados/image-id-foto.png');
  window.Attachments.openMessageFile(message, 'foto.png'); await new Promise(r=>setImmediate(r)); assert.equal(opened.at(-1).path, '/files/enviados/image-id-foto.png');
  opened.pop();
  const raw = '[Adjuntos: attachments/conversation-id/wallhaven-48m6ky.jpg (image/jpeg, 217431)]';
  const uncached = new Element();
  assert.equal(window.Attachments.renderMessage(uncached, raw, []), '');
  const fallback = uncached.children[0].children[0];
  assert.equal(fallback.children[1].children[0].textContent, 'wallhaven-48m6ky.jpg'); assert.match(fallback.children[1].children[1].textContent, /212 KB/);
  assert.equal(fallback.children[2].textContent, 'Ver');
  assert.equal(previews[0].args.path, 'attachments/conversation-id/wallhaven-48m6ky.jpg');
  previews[0].resolve('/files/cache/image.jpg'); await new Promise(r=>setImmediate(r));
  assert.equal(fallback.children[0].src, 'asset:/files/cache/image.jpg');
  fallback.handlers.click(); await new Promise(r=>setImmediate(r)); assert.equal(opened[1].path, '/files/cache/image.jpg');
  stored.set('nova-sent-images', JSON.stringify([...JSON.parse(stored.get('nova-sent-images')), {name:'wallhaven-48m6ky.jpg',path:'/local/wallhaven.jpg'}]));
  const cachedHistory = new Element(); assert.equal(window.Attachments.renderMessage(cachedHistory, 'Texto previo\n\n' + raw + '\n\n', []), 'Texto previo');
  assert.equal(previews[1].args.path, 'attachments/conversation-id/wallhaven-48m6ky.jpg');
  previews[1].reject(Error('offline')); await new Promise(r=>setImmediate(r));
  assert.equal(cachedHistory.children[0].children[0].title, 'Vista previa no disponible en este dispositivo');
  const multiple = new Element();
  assert.equal(window.Attachments.renderMessage(multiple, 'Hola\n[Adjuntos: attachments/a/a.pdf (application/pdf, 1024), attachments/b/b.png (image/png, 2048)]\n[Adjuntos: attachments/c/c.txt (text/plain, 3)]', []), 'Hola');
  assert.equal(multiple.children[0].children.length, 3);
  assert.match(multiple.children[0].children[0].children[1].children[1].textContent, /1 KB/);
  assert.match(multiple.children[0].children[1].children[1].children[1].textContent, /2 KB/);
  assert.match(multiple.children[0].children[2].children[1].children[1].textContent, /3 B/);
  const history = new Element(); window.Attachments.renderMessage(history,'Hola\n\n[Adjuntos: attachments/session/foto.png (image/png, 2)]', []);
  assert.equal(previews[3].args.path,'attachments/session/foto.png');
  previews[3].resolve('/files/cache/foto.png'); await new Promise(r=>setImmediate(r));
  assert.equal(history.children[0].children[0].children[0].src,'asset:/files/cache/foto.png');
  const stale = new Element(); window.Attachments.renderMessage(stale, '[Adjuntos: attachments/session/stale.png (image/png, 2)]', [{name:'stale.png',local_path:'/files/enviados/missing.png'}]);
  stale.children[0].children[0].children[0].handlers.error();
  assert.equal(previews[4].args.path,'attachments/session/stale.png'); previews[4].resolve('/files/cache/stale.png'); await new Promise(r=>setImmediate(r));
  assert.equal(stale.children[0].children[0].children[0].src,'asset:/files/cache/stale.png');
  const missing = new Element(); window.Attachments.renderMessage(missing, '[Adjuntos: attachments/session/missing.pdf (application/pdf, 2)]', [{name:'missing.pdf',local_path:'/files/missing.pdf'}]);
  missingPaths.add('/files/missing.pdf');
  const missingRow = missing.children[0].children[0], openedBefore = opened.length;
  missingRow.handlers.click(); await new Promise(r=>setImmediate(r));
  assert.equal(opened.length, openedBefore, 'missing cache must not open');
  assert.equal(previews.at(-1).args.path, 'attachments/session/missing.pdf');
  previews.at(-1).resolve('/files/cache/missing.pdf'); await new Promise(r=>setImmediate(r));
  assert.equal(opened.at(-1).path, '/files/cache/missing.pdf', 'missing cached file is re-fetched before opening');
  const plainHistory = new Element(); window.Attachments.renderMessage(plainHistory,'[Adjuntos: foto.png]', []); assert.equal(plainHistory.children[0].children[0].children[0].src,'asset:/files/enviados/image-id-foto.png');
  const other = new Element(); window.Attachments.renderMessage(other,'',[{name:'uno.pdf',id:'1'}]); assert.equal(other.children[0].children[0].children[1].children[0].textContent,'uno.pdf');
  image.handlers.error(); assert.equal(message.children[0].children[0].title,'Vista previa no disponible en este dispositivo');
  assert.equal(message.children[0].children[0].children[0].textContent, 'IMG', 'missing local image must show an icon');
  const failedPreview = new Element(); window.Attachments.renderMessage(failedPreview, '[Adjuntos: attachments/session/fail.png (image/png, 2)]', [{name:'fail.png',local_path:'/files/enviados/missing.png'}]);
  const failedRow = failedPreview.children[0].children[0]; failedRow.children[0].handlers.error();
  assert.equal(failedRow.children[0].textContent, 'IMG');
  previews.at(-1).reject(Error('offline')); await new Promise(r=>setImmediate(r));
  assert.equal(failedRow.children[0].textContent, 'IMG');
  const types = new Element();
  const files = ['a.png','b.pdf','c.docx','d.xlsx','e.pptx','f.txt'].map(name=>({name,path:'/files/'+name,mime:'application/octet-stream',size:1024}));
  window.Attachments.renderMessage(types,'',files);
  assert.equal(types.children[0].className,'message-attachments');
  for (const [index,file] of files.entries()) {
    const row=types.children[0].children[index];
    assert.equal(row.className,'message-attachment'); assert.equal(row.children[1].children[0].textContent,file.name);
    assert.equal(row.children[2].textContent,'Ver');
    if (!index) assert.equal(row.children[0].src,'asset:/files/a.png');
    else assert(['PDF','DOC','XLS','PPT','ARCH'].includes(row.children[0].textContent));
    row.handlers.click(); await new Promise(r=>setImmediate(r)); assert.equal(opened.at(-1).path,file.path);
  }
  const companions = new Element();
  window.Attachments.renderMessage(companions, '', [
    {name:'faro.docx',path:'/files/faro.docx'},
    {name:'faro.vista-previa (2).pdf',path:'/files/faro.vista-previa (2).pdf'},
    {name:'solo.vista-previa.pdf',path:'/files/solo.vista-previa.pdf'}
  ]);
  assert.deepEqual(companions.children[0].children.map(row=>row.children[1].children[0].textContent), ['faro.docx','solo.vista-previa.pdf']);
  companions.children[0].children[0].handlers.click(); await new Promise(r=>setImmediate(r));
  assert.equal(opened.at(-1).path, '/files/faro.vista-previa (2).pdf');
  const brokenCompanion = new Element();
  window.Attachments.renderMessage(brokenCompanion, '', [
    {name:'folder/broken.docx',path:'/files/broken.docx'},
    {name:'folder/broken.vista-previa.pdf',remote_path:'missing-preview'}
  ]);
  assert.equal(brokenCompanion.children[0].children.length, 1);
  const brokenRow = brokenCompanion.children[0].children[0];
  brokenRow.handlers.click(); await new Promise(r=>setImmediate(r));
  assert.equal(previews.at(-1).args.path, 'missing-preview');
  previews.at(-1).reject(Error('offline')); await new Promise(r=>setImmediate(r));
  assert.equal(brokenRow.title, 'Vista previa no disponible en este dispositivo');
  assert.equal(opened.at(-1).path, '/files/broken.docx');
  window.Attachments.openMessageFile(brokenCompanion, 'broken.docx'); await new Promise(r=>setImmediate(r));
  assert.equal(opened.at(-1).path, '/files/broken.docx');
  const css=fs.readFileSync(require('node:path').join(__dirname,'../dist/files.css'),'utf8');
  assert.match(css,/\.message-attachments\{[^}]*flex-direction:column/); assert.match(css,/\.message-file-icon\{[^}]*width:48px;height:48px/);
  view.clear();
  for (let i=0;i<205;i++) { selected=[{token:String(i),name:`foto${i}.png`,size:1}]; await button.handlers.click(); pending[6+i].resolve({transfer_id:`id${i}`,local_path:`/files/enviados/${i}.png`}); await new Promise(r=>setImmediate(r)); view.clear(); }
  assert.equal(JSON.parse(stored.get('nova-sent-images')).length,200);
  console.log('attachment chips, progress, removal, limits and errors passed');
})().catch(error => {console.error(error); process.exitCode=1;});
(async () => {
  const ids = ['workspace','pairing','fingerprint','endpoint','chat-input','chat-send','chat-stop','chat-form','connection'];
  const els = Object.fromEntries(ids.map(id => [id,new Element()]));
  const doc = new Element(); doc.getElementById = id => els[id];
  const calls = [], rendered = [], events = {};
  let ready = false, cleared = 0;
  const attach = {setEnabled(){}, ready:()=>ready, hasItems:()=>true, items:()=>[{id:'transfer-1',name:'uno.pdf'}], clear(){cleared++;}};
  const win = new Element(); win.SharedStyle=require('../dist/shared-style.js'); win.AvatarGesture=require('../dist/avatar-gesture.js');
  win.Attachments = {create:()=>attach};
  win.Comic = Object.fromEntries(['init','addHistory','setCurrent','clearCurrent','resetConversation','setState','setTheme','relayout','refreshAsks'].map(name => [name, (...args)=>rendered.push([name,...args])]));
  win.__TAURI__ = {event:{listen:async(name,fn)=>{events[name]=fn;}},core:{invoke:async(name,args)=>{calls.push([name,args]); if(name==='bridge_snapshot') return {conversation_id:'conv',transcript_version:1,messages:[],pairing:{active:false},'conn-state':{state:'Conectado'}}; if(name==='chat_send') return 'turn-1';}}};
  vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/app.js'),'utf8'), {window:win,document:doc,localStorage:{getItem(){}},setTimeout,clearTimeout,console});
  await new Promise(r=>setImmediate(r));
  els['chat-input'].value = 'hola';
  await els['chat-form'].handlers.submit({preventDefault(){}});
  assert.equal(calls.filter(([name])=>name==='chat_send').length,0,'upload must finish before sending');
  ready = true; await els['chat-form'].handlers.submit({preventDefault(){}});
  const send = calls.find(([name])=>name==='chat_send');
  assert.equal(send[1].text,'hola'); assert.deepEqual(Array.from(send[1].attachments),['transfer-1']);
  assert.equal(cleared,1); assert(rendered.some(([name,arg])=>name==='addHistory' && arg.attachments?.[0]?.name==='uno.pdf'));
  console.log('composer sends attachment IDs and renders names');
})().catch(error => {console.error(error); process.exitCode=1;});
