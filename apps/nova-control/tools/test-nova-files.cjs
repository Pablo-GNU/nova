const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const path = require('node:path');
class Element {
  constructor(tag='') { this.tag=tag; this.children=[]; this.handlers={}; this.dataset={}; this.textContent=''; this.hidden=false; this.classList={toggle(){},add(){},remove(){}}; }
  addEventListener(name,fn){this.handlers[name]=fn;} setAttribute(name,value){this[name]=value;} append(...nodes){this.children.push(...nodes);} replaceChildren(...nodes){this.children=nodes;} querySelector(){return new Element();}
}
const source = name=>fs.readFileSync(path.join(__dirname,'../dist',name),'utf8');
const tick=()=>new Promise(resolve=>setImmediate(resolve));
const storageData=new Map();
const storage={getItem:key=>storageData.get(key)||null,setItem:(key,value)=>storageData.set(key,value)};
let now=1000000;
class Clock extends Date { static now(){return now;} }
const received=[
  {name:'bosque.docx',path:'/files/bosque.docx',size:1024,mime:'application/vnd.openxmlformats-officedocument.wordprocessingml.document',received_at:1000,from:{kind:'core'}},
  {name:'bosque.vista-previa.pdf',path:'/files/bosque.vista-previa.pdf',size:1,mime:'application/pdf',received_at:1000,from:{kind:'core'}},
  {name:'bosque.png',path:'/files/bosque.png',size:2048,mime:'image/png',received_at:1000,from:{kind:'core'}},
  {name:'otro.txt',path:'/files/otro.txt',size:3,mime:'text/plain',received_at:1000,from:{kind:'node'}},
];
async function start(messages) {
  const events={}, calls=[], rendered=[], opened=[];
  const ids=['workspace','pairing','fingerprint','endpoint','chat-input','chat-send','chat-stop','chat-form','connection','chat-attach','chat-attachments','chat-attach-status'];
  const els=Object.fromEntries(ids.map(id=>[id,new Element()]));
  const doc=new Element(); doc.getElementById=id=>els[id]; doc.createElement=tag=>new Element(tag);
  const win=new Element(); win.localStorage=storage; win.crypto={randomUUID:()=> 'id'};
  win.filesView=Promise.resolve({openViewer:file=>opened.push(file)});
  win.__TAURI__={event:{listen:async(name,fn)=>{events[name]=fn;}},core:{convertFileSrc:p=>'asset:'+p,invoke:async(name,args)=>{calls.push(name); if(name==='attachment_preview') throw Error('Ruta de archivo no válida'); if(name==='bridge_snapshot') return {conversation_id:'conv',transcript_version:1,messages,pairing:{active:false},'conn-state':{state:'Conectado'}}; if(name==='files_received') return received.slice(); if(win.__mutation?.command===name) return win.__mutation.snapshot;}}};
  let mutate;
  win.Conversations={create:options=>{ mutate=options.mutate; return {update(){},setCurrentId(){}}; }};
  win.Comic=Object.fromEntries(['init','resetConversation','setState','setTheme','relayout','refreshAsks'].map(name=>[name,()=>{}]));
  win.Comic.addHistory=value=>rendered.push(value); win.Comic.setCurrent=value=>rendered.push(value); win.Comic.clearCurrent=()=>{};
  const context={window:win,document:doc,localStorage:storage,Date:Clock,setTimeout,clearTimeout,console,Promise};
  context.window.SharedStyle=require('../dist/shared-style.js'); context.window.AvatarGesture=require('../dist/avatar-gesture.js'); vm.runInNewContext(source('file-kind.js'),context); vm.runInNewContext(source('attachments.js'),context); vm.runInNewContext(source('app.js'),context);
  await tick(); await tick();
  return {events,rendered,opened,win,els,mutate,calls};
}
(async()=>{
  const a=await start([{role:'assistant',chat_id:'one',text:'Aquí tienes `bosque.docx` y bosque.png'}]);
  let msg=a.rendered.filter(x=>x.text?.includes('bosque.docx')).at(-1);
  assert.deepEqual(Array.from(msg.attachments, x=>x.name).sort(),['bosque.docx','bosque.png']);
  const container=new Element(); a.win.Attachments.renderMessage(container,'',msg.attachments);
  assert.equal(container.children[0].children.length,2);
  const docChip=container.children[0].children[0]; assert.equal(docChip.className,'message-attachment'); assert.equal(docChip.children[1].children[0].textContent,'bosque.docx'); assert.match(docChip.children[1].children[1].textContent,/1 KB/); assert.equal(docChip.children[2].textContent,'Ver');
  docChip.handlers.click(); await tick(); assert.equal(a.opened[0].path,'/files/bosque.docx');
  const imgChip=container.children[0].children[1]; assert.equal(imgChip.children[0].src,'asset:/files/bosque.png');
  imgChip.handlers.click(); await tick(); assert.equal(a.opened[1].path,'/files/bosque.png');
  for (const [command, field] of [['conversation_new','conversation_id'], ['conversation_resume','id']]) {
    a.win.__mutation={command,snapshot:{[field]:'conv',transcript_version:2,messages:[{role:'assistant',text:'Aquí bosque.docx'}]}};
    await a.mutate(command,{});
    const restored=a.rendered.filter(x=>x.text==='Aquí bosque.docx').at(-1);
    assert(restored.attachments.some(x=>x.name==='bosque.docx'), `${command} retains Nova files`);
  }
  const b=await start([{role:'assistant',text:'Aquí tienes `bosque.docx` y bosque.png'}]);
  msg=b.rendered.filter(x=>x.text?.includes('bosque.docx')).at(-1);
  assert.deepEqual(Array.from(msg.attachments,x=>x.name).sort(),['bosque.docx','bosque.png']);
  now=1100000;
  b.events['chat-event']({payload:{kind:'final',chat_id:'recent',text:'Listo',version:2}});
  const fallback={name:'sin-mencionar.pdf',path:'/files/sin-mencionar.pdf',size:5,mime:'application/pdf',received_at:1100,from:{kind:'core'}};
  received.push(fallback); b.events['files-received-changed']({payload:received.slice()}); await tick();
  msg=b.rendered.filter(x=>x.text==='Listo').at(-1); assert(msg.attachments.some(x=>x.name==='sin-mencionar.pdf'));
  now=1220000;
  const boundary={name:'limite.pdf',path:'/files/limite.pdf',size:5,mime:'application/pdf',received_at:1220,from:{kind:'core'}};
  received.push(boundary); b.events['files-received-changed']({payload:received.slice()}); await tick();
  msg=b.rendered.filter(x=>x.text==='Listo').at(-1); assert(msg.attachments.some(x=>x.name==='limite.pdf'));
  now=1221000;
  const late={name:'tarde.pdf',path:'/files/tarde.pdf',size:5,mime:'application/pdf',received_at:1221,from:{kind:'core'}};
  received.push(late); b.events['files-received-changed']({payload:received.slice()}); await tick();
  msg=b.rendered.filter(x=>x.text==='Listo').at(-1); assert(!msg.attachments.some(x=>x.name==='tarde.pdf'));
  const saved=JSON.parse(storage.getItem('nova-received-attachments')); assert(saved.length<=200); assert(!JSON.stringify(saved).includes('vista-previa'));
  storageData.clear(); received.splice(0,received.length);
  now=2000000;
  const stream=await start([]);
  received.push({name:'one.pdf',path:'/files/one.pdf',mime:'application/pdf',received_at:2000,from:{kind:'core'}});
  stream.events['files-received-changed']({payload:received.slice()});
  stream.events['chat-event']({payload:{kind:'delta',chat_id:'s1',text:'Listo',version:2}});
  assert.equal(storage.getItem('nova-received-attachments'),null,'streaming must not persist');
  stream.events['chat-event']({payload:{kind:'final',chat_id:'s1',text:'Listo',version:3}});
  const finalized=storage.getItem('nova-received-attachments');
  now=2050000;
  stream.events['chat-event']({payload:{kind:'delta',chat_id:'s2',text:'Listo',version:4}});
  received.push({name:'two.pdf',path:'/files/two.pdf',mime:'application/pdf',received_at:2050,from:{kind:'core'}});
  stream.events['files-received-changed']({payload:received.slice()});
  assert.equal(storage.getItem('nova-received-attachments'),finalized,'do not assign streaming files to an earlier reply');
  stream.events['chat-event']({payload:{kind:'final',chat_id:'s2',text:'Listo',version:5}});
  stream.events['files-received-changed']({payload:received.slice()});
  const replies=stream.rendered.filter(x=>x.text==='Listo').slice(-2);
  assert.deepEqual(Array.from(replies[0].attachments,x=>x.name),['one.pdf']);
  assert.deepEqual(Array.from(replies[1].attachments,x=>x.name),['two.pdf']);
  storageData.clear(); received.splice(0,received.length);
  const many=[];
  for(let i=0;i<205;i++) { const name=`doc${i}.pdf`; received.push({name,path:'/files/'+name,size:1,mime:'application/pdf',received_at:1000,from:{kind:'core'}}); many.push({role:'assistant',chat_id:String(i),text:'Aquí '+name}); }
  await start(many);
  const capped=JSON.parse(storage.getItem('nova-received-attachments')); assert.equal(capped.length,200); assert(!JSON.stringify(capped).includes('/files/doc0.pdf')); assert(JSON.stringify(capped).includes('/files/doc204.pdf'));
  console.log('Nova attachments match, fallback, persistence, viewer and hidden previews passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
