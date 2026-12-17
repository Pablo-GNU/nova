const assert = require('node:assert/strict');
const {connect} = require('../dist/avatar-native.js');
const {mount} = require('../dist/avatar.js');
async function retries() {
  const handlers={}, events=[], delays=[], errors=[]; let attempts=0;
  await connect({dispatch:e=>events.push(e)}, async (type,cb)=>{handlers[type]=cb;}, async ()=>{
    attempts++;
    if (attempts <= 12) {
      handlers['chat-event']({payload:{version:1,kind:'final',text:'old'}});
      assert.deepEqual(events, []);
      throw Error('offline');
    }
    handlers['chat-event']({payload:{version:2,kind:'final',text:'new'}});
    return {transcript_version:1,messages:[{role:'assistant',text:'old'}]};
  }, {onError:e=>errors.push(e.message),sleep:async ms=>delays.push(ms)});
  assert.equal(attempts,13); assert.equal(errors.length,12);
  assert(delays.every(ms=>ms<=30000)); assert.equal(delays.at(-1),30000);
  assert.deepEqual(events.map(e=>e.payload.text),['old','new']);
}
async function conversationRefresh() {
  const handlers={}, events=[]; let snapshots=0, resets=0;
  await connect({dispatch:e=>events.push(e),resetSnapshot:()=>resets++},async(t,cb)=>{handlers[t]=cb;},async()=>({transcript_version:++snapshots,messages:[{role:'assistant',text:snapshots===1?'old':'new'}]}));
  handlers['conversation-sync']({payload:{version:2}});
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(snapshots,2); assert.equal(resets,2); assert.equal(events.at(-1).payload.text,'new');
}
async function reconnect() {
  const handlers={}, events=[]; let snapshots=0;
  await connect({dispatch:e=>events.push(e)},async(t,cb)=>{handlers[t]=cb;},async()=>({transcript_version:++snapshots,messages: snapshots===1?[]:[{role:'assistant',text:'recovered'}]}));
  handlers['conn-state']({payload:{state:'Conectando'}});
  handlers['conn-state']({payload:{state:'Conectado'}});
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(snapshots,2); assert.equal(events.at(-1).payload.text,'recovered');
}
class Element {
  constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.clientWidth=1280;this.clientHeight=720;this.offsetHeight=150;}
  addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
  replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){} querySelectorAll(){return []}
}
async function snapshotQueue() {
  const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
  const elements=Object.fromEntries(ids.map(id=>[id,new Element()])); const doc=new Element();
  doc.getElementById=id=>elements[id]; doc.createElement=()=>new Element();
  const view=mount(doc,{send:async()=>{},answer:async()=>{},resolve:async()=>{}});
  const handlers={}; let messages=[{role:'assistant',chat_id:'5',text:'',status:'queued',position:3,local:true}];
  await connect(view,async(t,cb)=>{handlers[t]=cb;},async()=>({transcript_version:1,messages}));
  assert.equal(elements.form.children[0].textContent,'⏳ en cola (3)');
  messages=[{role:'assistant',chat_id:'5',text:'partial',status:'running',local:true}];
  handlers['conversation-sync']({payload:{}}); await new Promise(resolve=>setImmediate(resolve));
  assert.equal(elements.form.children[0].textContent,'');
}
async function versionGap() {
  const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
  const elements=Object.fromEntries(ids.map(id=>[id,new Element()])); const doc=new Element();
  doc.getElementById=id=>elements[id]; doc.createElement=()=>new Element();
  const view=mount(doc,{send:async()=>{}}), handlers={}; let snapshots=0;
  await connect(view,async(t,cb)=>{handlers[t]=cb;},async()=>({transcript_version:++snapshots===1?0:3,messages:[]}));
  handlers['chat-event']({payload:{kind:'delta',chat_id:'1',version:1,text:'Hola'}});
  handlers['chat-event']({payload:{kind:'delta',chat_id:'1',version:2,text:' mundo'}});
  assert.equal(view.getState().lastMessage,'Hola mundo');
  handlers['chat-event']({payload:{kind:'delta',chat_id:'1',version:4,text:'!'}});
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(snapshots,2,'version gap requests snapshot');
}
async function clicks() {
  const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
  const elements=Object.fromEntries(ids.map(id=>[id,new Element()])); const doc=new Element();
  doc.getElementById=id=>elements[id]; doc.createElement=()=>new Element();
  let failures=1; const calls=[];
  const view=mount(doc,{send:async()=>{},answer:async()=>calls.push('answer'),resolve:async()=>{calls.push('resolve');if(failures--)throw Error('offline');}});
  const ask={node:'n',session:'s',question_id:'q',attention_id:7,options:['yes','no']};
  view.dispatch({type:'nova-push',payload:{kind:'final',text:'Question',asks:[ask]}});
  await elements.choices.children[0].handlers.click();
  assert.deepEqual(elements.choices.children.map(e=>e.textContent),['Respuesta: yes','Reintentar resolución']);
  assert.match(elements.feedback.textContent,/offline/); assert.equal(view.getState().badgeCount,1);
  await elements.choices.children[1].handlers.click();
  assert.deepEqual(calls,['answer','resolve','resolve']); assert.deepEqual(elements.choices.children,[]);
  assert.equal(view.getState().badgeCount,0); assert.equal(elements['bubble-title'].textContent,'Nova · Reposo');
}
(async()=>{for(const test of [retries,reconnect,conversationRefresh,snapshotQueue,versionGap,clicks]) { try { await test(); console.log(test.name+' passed'); } catch(e) { console.error(test.name, e); process.exitCode=1; } }})();
