const assert = require('node:assert/strict');
let now=1200; Date.now=()=>now*1000;
const {mount} = require('../dist/files.js');
class Element {
  constructor(tag='') { this.tag=tag; this.children=[]; this.handlers={}; this.textContent=''; this.hidden=false; this.value=''; }
  addEventListener(name, fn) { this.handlers[name]=fn; }
  setAttribute(name, value) { this[name]=value; }
  append(...nodes) { this.children.push(...nodes); }
  appendChild(node) { this.children.push(node); }
  replaceChildren(...nodes) { this.children=nodes; }
}
const ids=['open','dialog','close','status','connection','received','outgoing','choose','form','selected','destination','path-row','path','submit','cancel','viewer','viewer-title','viewer-content','viewer-status','viewer-close','viewer-open','viewer-download','viewer-delete'];
const els=Object.fromEntries(ids.map(id=>['files-'+id,new Element()]));
const doc={getElementById:id=>els[id],createElement:tag=>new Element(tag),addEventListener(){}};
const dropdown={create:()=>new Element()};
const data=new Map([['nova-sent-images',JSON.stringify([{id:'image-1',name:'foto.png',path:'/files/foto.png',size:123,conversation:'chat',date:100}])]]);
const storage={getItem:key=>data.get(key)||null,setItem:(key,value)=>data.set(key,value)};
const events={}; let connected=false, failure=null, snapshot=[];
const tauri={core:{convertFileSrc:path=>'asset:'+path,invoke:async name=>{
  if(name==='files_received') return [];
  if(name==='files_outgoing') { if(failure) throw Error(failure); if(!connected) throw 'Sin conexión'; return snapshot; }
  if(name==='bridge_snapshot') return {'conn-state':{state:connected?'Conectado':'Sin conexión'}};
  throw Error(name);
}},event:{listen:async(name,cb)=>{events[name]=cb;}}};
const flush=()=>new Promise(resolve=>setImmediate(resolve));
(async()=>{
  const view=await mount(doc,tauri,dropdown,{storage}); await flush();
  connected=true; events['conn-state']({payload:{state:'Conectado'}}); await flush();
  assert.equal(els['files-connection'].textContent,'Conectado');
  els['files-status'].textContent='Enviando 50%';
  events['conn-state']({payload:{state:'Sin conexión'}});
  assert.equal(els['files-status'].textContent,'Enviando 50%');
  assert.equal(els['files-connection'].textContent,'Sin conexión');
  events['conn-state']({payload:{state:'Conectado'}}); await flush();
  assert.equal(els['files-status'].textContent,'Enviando 50%');
  let rows=els['files-outgoing'].children;
  assert.equal(rows.length,1); assert(rows[0].children.some(x=>x.textContent==='foto.png'));
  assert(rows[0].children.some(x=>x.src==='asset:/files/foto.png'));
  assert(rows[0].children.some(x=>x.textContent.includes('123')));
  assert(rows[0].children.some(x=>x.textContent.includes('chat')));
  snapshot=[{transfer_id:'image-1',name:'foto.png',to:{kind:'core'},state:'delivered',created_at:100},{transfer_id:'new',name:'nuevo.txt',to:{kind:'core'},state:'delivered',created_at:200}];
  events['files-outgoing-changed']({payload:snapshot});
  rows=els['files-outgoing'].children; assert.equal(rows.length,2); assert.equal(rows[0].children[0].textContent,'nuevo.txt');
  snapshot=[]; await mount(doc,tauri,dropdown,{storage}); await flush();
  assert.equal(els['files-outgoing'].children.length,2);
  failure='disco no disponible'; view.open(); await flush(); assert.match(els['files-connection'].textContent,/disco no disponible/); assert.equal(els['files-status'].textContent,'Enviando 50%');
  failure=null; view.open(); await flush(); assert.equal(els['files-status'].textContent,'Enviando 50%'); assert.equal(els['files-connection'].textContent,'Conectado');
  events['files-outgoing-changed']({payload:Array.from({length:205},(_,i)=>({transfer_id:'bulk-'+i,name:'f'+i,created_at:i+1000,to:{kind:'core'},state:'delivered'}))});
  assert.equal(els['files-outgoing'].children.length,200); assert.equal(JSON.parse(data.get('nova-files-outgoing')).length,200); assert.equal(els['files-outgoing'].children[0].children[0].textContent,'f204');
  now=4000000;
  events['files-outgoing-changed']({payload:[
    {transfer_id:'stale',name:'stale',created_at:now-601,state:'sending'},
    {transfer_id:'pending',name:'pending',created_at:now-600,state:'pending'},
    {transfer_id:'live',name:'live',created_at:now-700,state:'sending'},
    {transfer_id:'old',name:'old',created_at:now-30*86400-1,state:'delivered'},
    {transfer_id:'boundary',name:'boundary',created_at:now-30*86400,state:'delivered'},
  ]});
  events['files-outgoing-changed']({payload:[{transfer_id:'live',name:'live',created_at:now-700,state:'sending'}]});
  rows=els['files-outgoing'].children;
  const row=name=>rows.find(r=>r.children[0].textContent===name);
  assert(row('stale').children.some(x=>x.textContent==='Interrumpido'));
  assert(row('pending').children.some(x=>x.textContent==='Interrumpido'));
  assert(row('live').children.some(x=>x.textContent==='Enviando 0%'));
  assert.equal(row('old'),undefined); assert(row('boundary'));
  console.log('files connection and outgoing history passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
