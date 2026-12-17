const assert = require('node:assert/strict');
const {connect} = require('../dist/avatar-native.js');
const {mount} = require('../dist/avatar.js');
class Element {
  constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.clientWidth=340;this.clientHeight=384;this.offsetHeight=150;}
  addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
  replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){throw Error('automatic push must not focus')} querySelectorAll(){return []}
}
(async()=>{
  const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
  const e=Object.fromEntries(ids.map(id=>[id,new Element()])); e.bubble.hidden=true;
  const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
  const view=mount(doc,{}), handlers={};
  let snapshot={transcript_version:0,messages:[]};
  await connect(view,async(type,handler)=>{handlers[type]=handler},async()=>snapshot);
  const ask={node:'n',session:'s',question_id:'q',attention_id:7,options:['rojo','azul']};
  handlers['nova-push']({payload:{version:1,chat_id:'p',kind:'final',text:'Elige',asks:[ask]}});
  assert.equal(e.bubble.hidden,false);assert.equal(e.message.textContent,'Elige');
  assert.deepEqual(e.choices.children.map(x=>x.textContent),['rojo','azul']);
  assert.equal(e.stage.dataset.state,'attention');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');
  handlers['main-visible']({payload:{}});
  snapshot={transcript_version:2,messages:[{role:'assistant',origin:'push',chat_id:'new',text:'Nueva',asks:[{attention_id:8,options:['ok']}]}]};
  handlers['widget-visible']({payload:{}});
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(e.message.textContent,'Nueva');
  assert.deepEqual(e.choices.children.map(x=>x.textContent),['ok']);
  assert.equal(e.badge.attributes['aria-label'],'1 pendientes');
  handlers['nova-push']({payload:{version:3,chat_id:'unread',kind:'final',text:'Sin leer'}});
  assert.equal(e.badge.attributes['aria-label'],'2 pendientes');
  snapshot={transcript_version:3,messages:[...snapshot.messages,{role:'assistant',origin:'push',chat_id:'unread',text:'Sin leer'}]};
  handlers['conn-state']({payload:{state:'Conectado'}});
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(e.badge.attributes['aria-label'],'2 pendientes');
  let release, calls=0;
  const handlers2={}, e2=Object.fromEntries(ids.map(id=>[id,new Element()])); e2.bubble.hidden=true;
  const doc2=new Element();doc2.getElementById=id=>e2[id];doc2.createElement=()=>new Element();
  await connect(mount(doc2,{}),async(type,handler)=>{handlers2[type]=handler},async()=>{
    if (++calls===1) return {transcript_version:0,messages:[]};
    return await new Promise(resolve=>{release=resolve});
  });
  handlers2['widget-visible']({payload:{}});
  handlers2['nova-push']({payload:{version:1,chat_id:'during',kind:'final',text:'Durante'}});
  release({transcript_version:1,messages:[{role:'assistant',origin:'push',chat_id:'during',text:'Durante'}]});
  await new Promise(resolve=>setImmediate(resolve));
  assert.equal(e2.message.textContent,'Durante');
  assert.equal(e2.badge.attributes['aria-label'],'1 pendientes');
  console.log('native proactive push and visible snapshot reconcile');
})().catch(error=>{console.error(error);process.exitCode=1});
