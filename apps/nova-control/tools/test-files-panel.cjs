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
const ids=['files-open','files-dialog','files-close','files-status','files-received','files-outgoing','files-choose','files-form','files-selected','files-destination','files-path-row','files-path','files-submit','files-cancel'];
const elements=Object.fromEntries(ids.map(id=>[id,new Element()]));
const doc={getElementById:id=>elements[id],createElement:tag=>new Element(tag),addEventListener(){}};
let control;
const dropdown={create(){ control={children:[],value:'',handlers:{},replaceChildren(){this.children=[]},appendChild(item){this.children.push(item)},addEventListener(type,fn){this.handlers[type]=fn},choose(value){this.value=value;this.handlers.change()}}; return control; }};
const flush=()=>new Promise(resolve=>setImmediate(resolve));
(async()=>{
  const events={}, calls=[], sent=[]; let release;
  const received=[{name:'old.txt',path:'/old',size:10,received_at:1,from:{kind:'node',id:'desk'}},{name:'report.vista-previa.pdf',path:'/preview',size:5,received_at:3},{name:'new.png',path:'/new',size:25,received_at:2,from:{kind:'core'}}];
  const outgoing=['sending','pending','delivered','failed','expired'].map((state,i)=>({transfer_id:String(i),name:'file'+i,to:{kind:'node',id:'desk'},state,error:state==='failed'?'Error de prueba':null}));
  const tauri={core:{invoke:async (name,args)=>{calls.push([name,args]); if(name==='files_received')return received;if(name==='files_outgoing')return outgoing;if(name==='files_targets')return {nodes:[{id:'desk',online:false}],controls:[{id:'a',online:true},{id:'b',online:true}]};if(name==='file_send'){sent.push(args);if(sent.length===1)await new Promise(r=>release=r);return 'transfer';}if(name==='bridge_snapshot')return {conversation_id:'chat'};throw Error(name);}},event:{listen:async(name,cb)=>{events[name]=cb;}},dialog:{open:async()=>'/tmp/demo.txt'}};
  const view=await mount(doc,tauri,dropdown);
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
  assert.equal(sent[0].toKind,'node'); assert.equal(sent[0].toId,'desk'); assert.equal(sent[0].destPath,'/dest'); assert.equal(sent[0].path,'/tmp/demo.txt');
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
  events['files-received-changed']({payload:[{name:'event.txt',path:'/event',size:1,received_at:4}]});
  assert.equal(elements['files-received'].children[0].children[0].textContent,'event.txt');
  const fs=require('node:fs'), path=require('node:path');
  const html=fs.readFileSync(path.join(__dirname,'../dist/index.html'),'utf8');
  assert.match(html,/id="files-open"/); assert.match(html,/src="files.js"/); assert.match(html,/href="files.css"/);
  assert.match(fs.readFileSync(path.join(__dirname,'../dist/attention-view.js'),'utf8'),/files:window\.filesView/);
  view.close(); assert.equal(elements['files-dialog'].hidden,true);
  console.log('files panel lists, destination and sending passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
