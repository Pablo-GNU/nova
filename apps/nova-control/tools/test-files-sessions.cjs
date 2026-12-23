const assert=require('node:assert/strict');
const {mount}=require('../dist/files.js');
class Element { constructor(){this.children=[];this.handlers={};this.hidden=false;this.value='';this.textContent='';} addEventListener(k,f){this.handlers[k]=f;} append(...x){this.children.push(...x);} appendChild(x){this.children.push(x);} replaceChildren(...x){this.children=x;} setAttribute(k,v){this[k]=v;} }
const ids=['open','dialog','close','status','connection','received','outgoing','choose','form','selected','destination','path-row','path','note-row','note','submit','cancel','viewer','viewer-title','viewer-content','viewer-status','viewer-close','viewer-open','viewer-download','viewer-delete'];
const els=Object.fromEntries(ids.map(id=>['files-'+id,new Element()]));
const doc={getElementById:id=>els[id],createElement:()=>new Element(),addEventListener(){}};
let select; const dropdown={create(){return select={children:[],value:'',handlers:{},replaceChildren(){this.children=[]},appendChild(x){this.children.push(x)},addEventListener(k,f){this.handlers[k]=f},choose(v){this.value=v;this.handlers.change()}}}};
const flush=()=>new Promise(r=>setImmediate(r));
(async()=>{const calls=[]; let fail=true; const tauri={core:{invoke:async(name,args)=>{calls.push([name,args]);if(name==='files_pick')return [{name:'a.txt',token:'t'}];if(name==='files_targets')return {nodes:[{id:'desk/sub',online:true},{id:'down',online:false},{id:'bad',online:true}],controls:[]};if(name==='files_sessions'){if(args.node==='bad')return new Promise(()=>{});return [{id:'s:1',title:'Agent',cwd:'/work',state:'active'}];}if(name==='file_send'){if(fail)throw Error('Archivo entregado, pero no se pudo avisar a la sesión: ausente');return {transfer_id:'t'};}if(name==='bridge_snapshot')return {};return [];},convertFileSrc:x=>x},event:{listen:async()=>{}},opener:{}};
await mount(doc,tauri,dropdown); els['files-choose'].handlers.click();await flush();await flush();
assert.equal(els['files-form'].hidden,false);
assert.deepEqual(calls.filter(x=>x[0]==='files_sessions').map(x=>x[1].node),['desk/sub','bad']);
const option=select.children.find(x=>x.textContent==='desk/sub · Agent — /work');assert(option);
select.choose(option.value);assert.equal(els['files-path-row'].hidden,true);assert.equal(els['files-note-row'].hidden,false);
els['files-note'].value='hola';els['files-form'].handlers.submit({preventDefault(){}});await flush();
const args=calls.find(x=>x[0]==='file_send')[1];assert.equal(args.toKind,'node');assert.equal(args.toId,'desk/sub');assert.equal(args.session,'s:1');assert.equal(args.note,'hola');assert(args.destPath==null);assert.match(els['files-status'].textContent,/Archivo entregado, pero no se pudo avisar/);
select.choose('node:desk/sub');assert.equal(els['files-path-row'].hidden,false);assert.equal(els['files-note-row'].hidden,true);
console.log('files session destinations passed');})().catch(e=>{console.error(e);process.exitCode=1});
