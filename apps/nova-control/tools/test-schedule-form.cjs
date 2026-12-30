const {test}=require('node:test');
const assert=require('node:assert/strict');
const {mount}=require('../dist/schedules.js');
class Element {
 constructor(tag,doc){Object.assign(this,{tagName:tag,doc,children:[],handlers:{},attrs:{},textContent:'',value:'',hidden:false});}
 append(...nodes){this.children.push(...nodes);} replaceChildren(...nodes){this.children=nodes;}
 addEventListener(k,f){(this.handlers[k] ||= []).push(f);} setAttribute(k,v){this.attrs[k]=String(v);} getAttribute(k){return this.attrs[k]??null;} focus(){this.doc.activeElement=this;}
 fire(k,extra={}){for(const f of this.handlers[k]||[]) f({target:this,preventDefault(){},stopPropagation(){},...extra});}
}
const all=n=>[n,...n.children.flatMap(all)], find=(n,p)=>all(n).find(p), tick=()=>new Promise(setImmediate);
test('creation, editing, errors and deletion confirmation',async()=>{
 const doc={createElement(tag){return new Element(tag,this)},createElementNS(_,tag){return this.createElement(tag)}};
 const ids=['schedules-open','schedules-dialog','schedules-close','schedules-back','schedules-title','schedules-status','schedules-items'];const nodes=Object.fromEntries(ids.map(id=>[id,doc.createElement('div')]));doc.getElementById=id=>nodes[id];
 const task={id:'a',name:'Noticias',instruction:'Busca noticias',cron:'15 8 * * 1-5',enabled:true,deliver:{ntfy:true,conversation:false,voice_device:null}}; let allow=false,fail=false;const calls=[];
 const transport={list:async()=>({ok:true,tasks:[task],control_id:'pc'}),upsert:async value=>{calls.push(value);return fail?{ok:false,error:{message:'Cron rechazado'}}:{ok:true,task:{...task,...value,id:value.id||'new'}}},delete:async id=>{calls.push(id);return {ok:true}}};
 await mount(doc,transport,async()=>{}, {confirm:()=>allow});nodes['schedules-open'].fire('click');await tick();const items=nodes['schedules-items'];const text=s=>find(items,n=>n.textContent===s);const input=s=>find(items,n=>n.getAttribute('aria-label')===s);
 text('+ Nueva tarea').fire('click');text('Guardar').fire('click');assert.equal(calls.length,0);input('Nombre').value='Resumen';input('Qué tiene que hacer').value='Busca';text('Guardar').fire('click');await tick();assert.equal(calls[0].name,'Resumen');assert.equal(calls[0].deliver.voice_device,null);
 text('Editar todo').fire('click');assert.equal(input('Nombre').value,'Noticias');input('Qué tiene que hacer').value='Borrador';text('Borrar tarea').fire('click');await tick();assert.equal(calls.length,1);
 fail=true;text('Guardar').fire('click');await tick();assert.equal(input('Qué tiene que hacer').value,'Borrador');assert(text('Cron rechazado'));assert.equal(calls[1].id,'a');
 allow=true;text('Borrar tarea').fire('click');await tick();assert.equal(calls[2],'a');assert(!text('Noticias'));
});
