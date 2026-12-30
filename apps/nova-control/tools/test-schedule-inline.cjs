const {test}=require('node:test');
const assert=require('node:assert/strict');
const {mount}=require('../dist/schedules.js');
class Element {
 constructor(tag,doc){Object.assign(this,{tagName:tag,doc,children:[],handlers:{},attrs:{},textContent:'',value:'',hidden:false});}
 get textContent(){return this._textContent+this.children.map(n=>n.textContent).join('');} set textContent(value){this._textContent=String(value);}
 append(...nodes){this.children.push(...nodes);} replaceChildren(...nodes){this.children=nodes;}
 addEventListener(k,f){(this.handlers[k] ||= []).push(f);} setAttribute(k,v){this.attrs[k]=String(v);} getAttribute(k){return this.attrs[k]??null;} focus(){this.doc.activeElement=this;}
 fire(k,extra={}){for(const f of this.handlers[k]||[]) f({target:this,preventDefault(){},stopPropagation(){},...extra});}
}
const all=n=>[n,...n.children.flatMap(all)], find=(n,p)=>all(n).find(p), tick=()=>new Promise(setImmediate);
test('inline editors preserve drafts on refresh and restore focus; saves use legacy device payload',async()=>{
 const doc={activeElement:null,createElement(tag){return new Element(tag,this)},createElementNS(_,tag){return this.createElement(tag)}};
 const ids=['schedules-open','schedules-dialog','schedules-close','schedules-back','schedules-title','schedules-status','schedules-items','schedule-form','schedule-preset','schedule-voice','schedule-delete']; const nodes=Object.fromEntries(ids.map(id=>[id,doc.createElement('div')])); doc.getElementById=id=>nodes[id];
 const task={id:'a',name:'A',instruction:'Original',cron:'0 7 * * *',enabled:true,deliver:{conversation:true,ntfy:false,voice_device:null}}; let changed, payload;
 const transport={list:async()=>({ok:true,tasks:[task],control_id:'pc'}),upsert:async value=>{payload=value;return {ok:true,task:{...task,...value}}}};
 await mount(doc,transport,async(_,fn)=>{changed=fn},{confirm:()=>false}); nodes['schedules-open'].fire('click');await tick();
 const items=nodes['schedules-items'], panel=find(items,n=>n.getAttribute('aria-label')==='Cambiar qué hace'); assert(panel); panel.fire('click');
 const editor=find(items,n=>n.className==='task-editor'), input=find(editor,n=>n.getAttribute('aria-label')==='Qué tiene que hacer'); assert.equal(doc.activeElement,input); input.value='Borrador'; input.fire('input');
 changed({payload:[task,{...task,id:'b',name:'B'}]}); assert.equal(find(items,n=>n.className==='task-editor'),editor); assert.equal(input.value,'Borrador');
 find(editor,n=>n.textContent==='Guardar').fire('click');await tick();assert.equal(payload.instruction,'Borrador');assert.equal(payload.deliver.voice_device,null);assert(!('voice_devices' in payload.deliver));assert(find(items,n=>n.textContent==='Borrador'));assert.equal(doc.activeElement.getAttribute('aria-label'),'Cambiar qué hace');
});

test('switching a dirty editor confirms, escape stops propagation, and multiple voices are saved',async()=>{
 const doc={activeElement:null,createElement(tag){return new Element(tag,this)},createElementNS(_,tag){return this.createElement(tag)}};
 const ids=['schedules-open','schedules-dialog','schedules-close','schedules-back','schedules-title','schedules-status','schedules-items','schedule-form','schedule-preset','schedule-voice','schedule-delete'];const nodes=Object.fromEntries(ids.map(id=>[id,doc.createElement('div')]));doc.getElementById=id=>nodes[id];
 const task={id:'a',name:'A',instruction:'Original',cron:'0 7 * * *',enabled:true,deliver:{conversation:true,ntfy:false,voice_devices:[]}};let payload,allow=false;const confirms=[];
 const transport={list:async()=>({ok:true,tasks:[task],control_id:'pc'}),voiceTargets:()=>[{id:'pc',name:'PC',online:true},{id:'other',name:'Otro',online:true}],upsert:async value=>{payload=value;return {ok:true,task:{...task,...value}}}};
 await mount(doc,transport,async()=>{}, {confirm:message=>{confirms.push(message);return allow}});nodes['schedules-open'].fire('click');await tick();const items=nodes['schedules-items'];const label=s=>find(items,n=>n.getAttribute('aria-label')===s);const text=s=>find(items,n=>n.textContent===s);
 label('Cambiar qué hace').fire('click');let editor=find(items,n=>n.className==='task-editor');label('Qué tiene que hacer').value='Borrador';text('+ Nueva tarea').fire('click');assert.equal(confirms[0],'Hay cambios sin guardar. ¿Descartarlos?');assert.equal(find(items,n=>n.className==='task-editor'),editor);
 allow=true;text('+ Nueva tarea').fire('click');editor=find(items,n=>n.className==='task-editor');assert.notEqual(editor,undefined);let stopped=false;editor.fire('keydown',{key:'Escape',stopPropagation(){stopped=true}});assert(stopped);assert.equal(find(items,n=>n.className==='task-editor'),undefined);assert.equal(doc.activeElement.textContent,'+ Nueva tarea');
 label('Cambiar dónde te avisa').fire('click');text('PC').fire('click');text('Otro').fire('click');text('Guardar').fire('click');await tick();assert.deepEqual(payload.deliver.voice_devices,['pc','other']);assert(!('voice_device' in payload.deliver));
});
