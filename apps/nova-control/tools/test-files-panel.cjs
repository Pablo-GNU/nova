const assert = require('node:assert/strict');
const {mount} = require('../dist/files.js');
class Element {
  constructor(tag='') { this.tag=tag; this.children=[]; this.handlers={}; this.hidden=false; this.value=''; this.textContent=''; }
  addEventListener(type, fn) { this.handlers[type]=fn; }
  setAttribute(name,value) { this[name]=value; }
  append(...children) { this.children.push(...children); }
  appendChild(child) { this.children.push(child); }
  replaceChildren(...children) { this.children=children; }
}
const ids=['files-open','files-dialog','files-close','files-status','files-connection','files-received','files-outgoing','files-choose','files-form','files-selected','files-destination','files-path-row','files-path','files-note-row','files-note','files-submit','files-cancel','files-viewer','files-viewer-title','files-viewer-content','files-viewer-status','files-viewer-close','files-viewer-open','files-viewer-download','files-viewer-delete'];
const elements=Object.fromEntries(ids.map(id=>[id,new Element()]));
const doc={getElementById:id=>elements[id],createElement:tag=>new Element(tag),addEventListener(){}};
let control;
const dropdown={create(){ control={children:[],value:'',handlers:{},replaceChildren(){this.children=[]},appendChild(item){this.children.push(item)},addEventListener(type,fn){this.handlers[type]=fn},choose(value){this.value=value;this.handlers.change()}}; return control; }};
const flush=()=>new Promise(resolve=>setImmediate(resolve));
(async()=>{
  const events={}, calls=[], sent=[], opened=[], confirmations=[]; let release, allowDelete=false, failPath=null;
  const received=[{name:'old.txt',path:'/old',size:10,received_at:1,from:{kind:'node',id:'desk'}},{name:'report.vista-previa.pdf',path:'/preview',size:5,received_at:3,from:{kind:'core'}},{name:'new.png',path:'/new',size:25,received_at:2,from:{kind:'core'}}];
  const outgoing=['sending','pending','delivered','failed','expired'].map((state,i)=>({transfer_id:String(i),name:'file'+i,to:{kind:'node',id:'desk'},state,error:state==='failed'?'Error de prueba':null}));
  const tauri={core:{convertFileSrc:path=>'asset:'+path,invoke:async (name,args)=>{calls.push([name,args]); if(name==='files_received')return received;if(name==='files_outgoing')return outgoing;if(name==='file_save_as')return '/saved/image.JPG';if(name==='files_pick')return [{token:'picked',name:'demo.txt',size:10}];if(name==='files_targets')return {nodes:[{id:'desk',online:false}],controls:[{id:'a',online:true},{id:'b',online:true}]};if(name==='file_send'){sent.push(args);if(sent.length===1)await new Promise(r=>release=r);return 'transfer';}if(name==='file_delete'){if(args.path===failPath)throw Error('No se pudo borrar');const index=received.findIndex(file=>file.path===args.path);if(index>=0)received.splice(index,1);events['files-received-changed']({payload:received.slice()});return;}if(name==='bridge_snapshot')return {conversation_id:'chat'};throw Error(name);}},event:{listen:async(name,cb)=>{events[name]=cb;}},dialog:{open:async()=>'/tmp/demo.txt'},opener:{openPath:async path=>opened.push(path)}};
  let releaseListen;
  const originalListen=tauri.event.listen;
  tauri.event.listen=(name,cb)=>name==='files-received-changed' ? new Promise(resolve=>{ releaseListen=()=>{events[name]=cb; resolve();}; }) : originalListen(name,cb);
  const mounting=mount(doc,tauri,dropdown,{confirm:message=>{confirmations.push(message);return allowDelete;}});
  elements['files-dialog'].hidden=true;
  assert.doesNotThrow(()=>elements['files-open'].handlers.click());
  assert.equal(elements['files-dialog'].hidden,false);
  releaseListen();
  await mounting;
  tauri.event.listen=async(name,cb)=>{ if(name==='files-received-changed') throw Error('listen failed'); events[name]=cb; };
  const rejectedView=await mount(doc,tauri,dropdown,{confirm:()=>false});
  elements['files-dialog'].hidden=true; elements['files-open'].handlers.click(); assert.equal(elements['files-dialog'].hidden,false);
  rejectedView.close();
  tauri.event.listen=originalListen;
  const view=await mount(doc,tauri,dropdown,{confirm:message=>{confirmations.push(message);return allowDelete;}});
  elements['files-open'].handlers.click(); await flush();
  assert.equal(elements['files-dialog'].hidden,false);
  assert.deepEqual(elements['files-received'].children.map(row=>row.children[0].textContent),['new.png','old.txt']);
  const rendered=elements['files-outgoing'].children.map(row=>row.children.map(child=>child.textContent).join(' '));
  for(const label of ['Enviando 0%','Pendiente','Entregado','Falló','Caducó']) assert(rendered.some(text=>text.includes(label)),label);
  assert(rendered.some(text=>text.includes('Error de prueba')));
  elements['files-choose'].handlers.click(); await flush();
  assert.deepEqual(control.children.map(item=>item.textContent),['Nova','desk (desconectado)','Mis otros dispositivos']);
  control.choose('node:desk'); assert.equal(elements['files-path-row'].hidden,false);
  elements['files-path'].value='/dest';
  elements['files-form'].handlers.submit({preventDefault(){}}); await flush();
  assert.equal(sent[0].toKind,'node'); assert.equal(sent[0].toId,'desk'); assert.equal(sent[0].destPath,'/dest'); assert.equal(sent[0].token,'picked'); assert.equal(sent[0].path,undefined);
  events['file-progress']({payload:{upload_id:sent[0].uploadId,sent:5,total:10}}); assert(elements['files-status'].textContent.includes('50%'));
  assert(elements['files-outgoing'].children.some(row=>row.children.some(child=>child.textContent==='Enviando 50%')));
  release(); await flush();
  elements['files-choose'].handlers.click(); await flush(); control.choose('controls');
  elements['files-form'].handlers.submit({preventDefault(){}}); await flush(); await flush();
  assert.deepEqual(sent.slice(1).map(x=>[x.toKind,x.toId,x.destPath]),[['control','a',null],['control','b',null]]);
  assert(calls.some(([name])=>name==='files_targets'));
  elements['files-choose'].handlers.click(); await flush();
  elements['files-form'].handlers.submit({preventDefault(){}}); await flush(); await flush();
  assert.deepEqual([sent[3].toKind,sent[3].toId,sent[3].destPath,sent[3].conversation],['core',null,null,'chat']);
  const viewerFiles=[{name:'image.JPG',path:'/files/image.JPG',mime:'image/jpeg'}, {name:'guide.pdf',path:'/files/guide.pdf',mime:'application/pdf'}, {name:'report.docx',path:'/files/report.docx'}, {name:'report.vista-previa.pdf',path:'/files/report.vista-previa.pdf',mime:'application/pdf',from:{kind:'core'}}, {name:'missing.vista-previa.pdf',path:'/files/missing.vista-previa.pdf',mime:'application/pdf',from:{kind:'core'}}, {name:'plain.xyz',path:'/files/plain.xyz'}, ...['doc','docx','xls','xlsx','ppt','pptx','odt','ods','odp','rtf'].map(ext=>({name:'missing.'+ext,path:'/files/missing.'+ext}))];
  received.splice(0,received.length,...viewerFiles);
  events['files-received-changed']({payload:received.slice()});
  for (const [name, kind] of [['image.JPG','image'],['guide.pdf','pdf'],['report.docx','word'],['missing.xlsx','excel'],['missing.pptx','powerpoint'],['plain.xyz','other']]) {
    const row=elements['files-received'].children.find(row=>row.children[0].textContent===name);
    assert(row, name); assert.equal(row.role,'button'); assert.equal(row.tabIndex,0); assert.notEqual(row.children[0].tag,'button');
    const visual=row.children.find(child=>child.className?.includes('files-type'));
    assert(visual, name); assert.equal(visual['data-kind'],kind);
    if (kind==='image') assert.equal(visual.src,'asset:/files/image.JPG');
    row.handlers.click(); assert.equal(elements['files-viewer-title'].textContent,name);
    row.handlers.keydown({key:'Enter',preventDefault(){}}); assert.equal(elements['files-viewer-title'].textContent,name);
  }
  const click=name=>{ const row=elements['files-received'].children.find(row=>row.children[0].textContent===name); assert(row,name); row.handlers.click(); };
  assert(!elements['files-received'].children.some(row=>row.children[0].textContent==='report.vista-previa.pdf'));
  const genericImage={name:'generic.png',path:'/files/generic.png',mime:'application/octet-stream'};
  received.push(genericImage); events['files-received-changed']({payload:received.slice()});
  const genericRow=elements['files-received'].children.find(row=>row.children[0].textContent==='generic.png');
  assert.equal(genericRow.children.find(child=>child['data-kind']==='image').src,'asset:/files/generic.png');
  genericRow.handlers.click(); assert.equal(elements['files-viewer-content'].children[0].tag,'img'); assert.equal(elements['files-viewer-content'].children[0].src,'asset:/files/generic.png');
  click('image.JPG'); assert.equal(elements['files-viewer'].hidden,false); assert.equal(elements['files-viewer-content'].children[0].tag,'img'); assert.equal(elements['files-viewer-content'].children[0].src,'asset:/files/image.JPG');
  elements['files-viewer-download'].handlers.click(); await flush(); assert.deepEqual(calls.filter(([name])=>name==='file_save_as').map(([,args])=>args.path),['/files/image.JPG']);
  elements['files-viewer-open'].handlers.click(); await flush(); assert.deepEqual(opened,['/files/image.JPG']);
  click('guide.pdf'); assert.equal(elements['files-viewer-content'].children[0].tag,'iframe'); assert.equal(elements['files-viewer-content'].children[0].src,'asset:/files/guide.pdf'); assert.equal(elements['files-viewer-content'].children[0].sandbox,'');
  click('report.docx'); assert.equal(elements['files-viewer-content'].children[0].tag,'iframe'); assert.equal(elements['files-viewer-content'].children[0].src,'asset:/files/report.vista-previa.pdf');
  for(const ext of ['doc','docx','xls','xlsx','ppt','pptx','odt','ods','odp','rtf']) { click('missing.'+ext); assert.equal(elements['files-viewer-content'].children[0].src,'asset:/files/missing.vista-previa.pdf'); }
  received.splice(received.findIndex(file=>file.name==='missing.vista-previa.pdf'),1); events['files-received-changed']({payload:received.slice()});
  for(const ext of ['doc','docx','xls','xlsx','ppt','pptx','odt','ods','odp','rtf']) { click('missing.'+ext); assert.equal(elements['files-viewer-content'].children[0].textContent,'Vista previa no disponible'); }
  click('plain.xyz'); assert.equal(elements['files-viewer-content'].children[0].textContent,'📄');
  allowDelete=true; failPath='/files/plain.xyz'; elements['files-viewer-delete'].handlers.click(); await flush();
  assert.match(elements['files-viewer-status'].textContent,/No se pudo borrar/); assert.equal(elements['files-viewer'].hidden,false); assert(received.some(file=>file.name==='plain.xyz'));
  allowDelete=false; failPath=null; calls.length=0;
  click('report.docx'); elements['files-viewer-delete'].handlers.click(); await flush();
  assert.equal(confirmations.at(-1),'¿Borrar report.docx de este dispositivo?'); assert.equal(calls.filter(([name])=>name==='file_delete').length,0);
  allowDelete=true; elements['files-viewer-delete'].handlers.click(); await flush();
  assert.deepEqual(calls.filter(([name])=>name==='file_delete').map(([,args])=>args.path),['/files/report.docx','/files/report.vista-previa.pdf']);
  assert.equal(elements['files-viewer'].hidden,true); assert(!received.some(file=>file.name.startsWith('report.')));
  received.push({name:'partial.doc',path:'/files/partial.doc'},{name:'partial.vista-previa.pdf',path:'/files/partial.vista-previa.pdf',mime:'application/pdf',from:{kind:'core'}});
  events['files-received-changed']({payload:received.slice()}); click('partial.doc'); failPath='/files/partial.vista-previa.pdf';
  elements['files-viewer-delete'].handlers.click(); await flush();
  assert.equal(elements['files-viewer'].hidden,true); assert.match(elements['files-status'].textContent,/No se pudo borrar la vista previa/);
  assert(!received.some(file=>file.name==='partial.doc')); assert(received.some(file=>file.name==='partial.vista-previa.pdf'));
  received.push({name:'unsafe.svg',path:'/files/unsafe.svg',mime:'image/svg+xml'}, {name:'fake.pdf',path:'/files/fake.pdf',mime:'text/html'}, {name:'strange.vista-previa.pdf',path:'/files/strange.vista-previa.pdf',mime:'application/pdf',from:{kind:'node'}}, {name:'strange.docx',path:'/files/strange.docx'}, {name:'run.EXE',path:'/files/run.EXE'});
  events['files-received-changed']({payload:received.slice()});
  click('unsafe.svg'); assert.equal(elements['files-viewer-content'].children[0].textContent,'📄');
  click('fake.pdf'); assert.equal(elements['files-viewer-content'].children[0].textContent,'📄');
  click('strange.vista-previa.pdf'); click('strange.docx'); assert.equal(elements['files-viewer-content'].children[0].textContent,'Vista previa no disponible');
  allowDelete=false; click('run.EXE'); elements['files-viewer-open'].handlers.click(); await flush(); assert.equal(confirmations.at(-1),'Este tipo de archivo puede ejecutar programas. ¿Abrirlo de todos modos?'); assert(!opened.includes('/files/run.EXE'));
  allowDelete=true; elements['files-viewer-open'].handlers.click(); await flush(); assert(opened.includes('/files/run.EXE'));
  calls.length=0; click('strange.docx'); elements['files-viewer-delete'].handlers.click(); await flush();
  assert.deepEqual(calls.filter(([name])=>name==='file_delete').map(([,args])=>args.path),['/files/strange.docx']); assert(received.some(file=>file.name==='strange.vista-previa.pdf'));
  for (const [mime,tag] of [['image/png','img'],['image/jpeg','img'],['image/gif','img'],['image/webp','img'],['image/bmp','p'],['image/avif','p'],['image/svg+xml','p']]) {
    const file={name:`mime-${mime.slice(6)}.bin`,path:`/files/mime-${mime.slice(6)}.bin`,mime}; received.push(file); events['files-received-changed']({payload:received.slice()}); click(file.name); assert.equal(elements['files-viewer-content'].children[0].tag,tag);
  }
  for (const ext of ['exe','msi','bat','cmd','com','ps1','vbs','js','jse','wsf','lnk','scr','sh','app','dmg','pkg','jar','reg','hta','msc','cpl','pif','url','appref-ms','html','htm','xhtml','svg','iso','img','vhd','vhdx','xll','xla','xlam','docm','xlsm','pptm','application','gadget','inf','ins','isp','mst','msp','psc1','ps1xml','psm1','website','settingcontent-ms']) {
    const file={name:`danger.${ext}`,path:`/files/danger.${ext}`}; received.push(file); events['files-received-changed']({payload:received.slice()}); click(file.name); allowDelete=false; const count=opened.length; elements['files-viewer-open'].handlers.click(); await flush(); assert.equal(opened.length,count,ext); assert.equal(confirmations.at(-1),'Este tipo de archivo puede ejecutar programas. ¿Abrirlo de todos modos?'); allowDelete=true; elements['files-viewer-open'].handlers.click(); await flush(); assert.equal(opened.at(-1),file.path,ext);
  }
  const fs=require('node:fs'), path=require('node:path');
  const html=fs.readFileSync(path.join(__dirname,'../dist/index.html'),'utf8');
  assert.match(html,/id="files-open"/); assert.match(html,/src="files.js"/); assert.match(html,/href="files.css"/);
  assert.match(html,/id="files-viewer-open"[^>]*>Abrir con…/); assert.match(html,/id="files-viewer-download"[^>]*>Descargar/); assert.match(html,/id="files-viewer-delete"[^>]*>Borrar/);
  assert.match(fs.readFileSync(path.join(__dirname,'../dist/attention-view.js'),'utf8'),/files:window\.filesView/);
  const bridge=fs.readFileSync(path.join(__dirname,'../../../crates/nova-control-bridge/src/files.rs'),'utf8');
  assert.match(bridge,/if name == "enviados" \|\| name == "cache" \|\| is_partial_name\(&name\) \{ continue; \}/);
  view.close(); assert.equal(elements['files-dialog'].hidden,true);
  console.log('files panel lists, destination and sending passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
