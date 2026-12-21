const assert=require('node:assert/strict');
const {mount}=require('../dist/schedules.js');
class Element {
  constructor(tag='div'){this.tagName=tag;this.children=[];this.handlers={};this.hidden=false;this.textContent='';this.value='';this.checked=false;this.disabled=false;}
  append(...nodes){this.children.push(...nodes);} replaceChildren(...nodes){this.children=nodes;}
  addEventListener(name,fn){this.handlers[name]=fn;} setAttribute(name,value){this[name]=value;}
}
const tick=()=>new Promise(setImmediate);
const find=(e,text)=>[e,...e.children.flatMap(function walk(n){return [n,...n.children.flatMap(walk)];})].find(n=>n.textContent===text);
(async()=>{
  const ids=['schedules-open','schedules-dialog','schedules-close','schedules-back','schedules-title','schedules-status','schedules-items','schedule-form','schedule-name','schedule-instruction','schedule-preset','schedule-time','schedule-day','schedule-cron','schedule-time-row','schedule-day-row','schedule-cron-row','schedule-ntfy','schedule-conversation','schedule-voice','schedule-device','schedule-save','schedule-delete'];
  const e=Object.fromEntries(ids.map(id=>[id,new Element()]));
  const doc={getElementById:id=>e[id],createElement:tag=>new Element(tag)};
  const task={id:'a',name:'Noticias',instruction:'Busca noticias',cron:'15 8 * * 1-5',enabled:false,deliver:{ntfy:true,conversation:false,voice_device:'otro'}};
  let confirm=false, error=false; const calls=[];
  const transport={list:async()=>({ok:true,tasks:[task],control_id:'propio'}),runs:async()=>({ok:true,runs:[]}),upsert:async value=>{calls.push(['upsert',value]);return error?{ok:false,error:{message:'Cron rechazado'}}:{ok:true,task:{...task,...value,id:value.id || 'new'}};},delete:async id=>{calls.push(['delete',id]);return {ok:true};}};
  await mount(doc,transport,async()=>{}, {confirm:()=>confirm});
  e['schedules-open'].handlers.click(); await tick();
  find(e['schedules-items'],'Nueva tarea').handlers.click();
  e['schedule-form'].handlers.submit({preventDefault(){}}); await tick();
  assert.match(e['schedules-status'].textContent,/nombre y una instrucción/); assert.equal(calls.length,0);
  e['schedule-name'].value='Resumen';e['schedule-instruction'].value='Busca';e['schedule-preset'].value='weekly';e['schedule-time'].value='07:30';e['schedule-day'].value='2';e['schedule-ntfy'].checked=true;e['schedule-conversation'].checked=true;e['schedule-voice'].checked=true;e['schedule-device'].value='propio';
  e['schedule-form'].handlers.submit({preventDefault(){}});await tick();
  assert.deepEqual(calls[0],['upsert',{name:'Resumen',instruction:'Busca',cron:'30 7 * * 2',deliver:{ntfy:true,conversation:true,voice_device:'propio'}}]);
  find(e['schedules-items'],'Noticias').handlers.click();await tick();find(e['schedules-items'],'Editar').handlers.click();
  assert.equal(e['schedule-name'].value,'Noticias');assert.equal(e['schedule-instruction'].value,'Busca noticias');assert.equal(e['schedule-preset'].value,'weekdays');assert.equal(e['schedule-time'].value,'08:15');assert.equal(e['schedule-device'].value,'otro');
  e['schedule-delete'].handlers.click();await tick();assert.equal(calls.length,1);
  error=true;e['schedule-form'].handlers.submit({preventDefault(){}});await tick();assert.match(e['schedules-status'].textContent,/Cron rechazado/);
  assert.deepEqual(calls[1],['upsert',{id:'a',name:'Noticias',instruction:'Busca noticias',cron:'15 8 * * 1-5',deliver:{ntfy:true,conversation:false,voice_device:'otro'}}]);
  confirm=true;e['schedule-delete'].handlers.click();await tick();assert.deepEqual(calls[2],['delete','a']);
  console.log('schedule form create, edit, confirmation and error passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
