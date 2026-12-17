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
  await connect(view,async(type,handler)=>{handlers[type]=handler},async()=>({transcript_version:0,messages:[]}));
  const ask={node:'n',session:'s',question_id:'q',attention_id:7,options:['rojo','azul']};
  handlers['nova-push']({payload:{version:1,chat_id:'p',kind:'final',text:'Elige',asks:[ask]}});
  assert.equal(e.bubble.hidden,false);assert.equal(e.message.textContent,'Elige');
  assert.deepEqual(e.choices.children.map(x=>x.textContent),['rojo','azul']);
  assert.equal(e.stage.dataset.state,'attention');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');
  console.log('native proactive push opens avatar without focus');
})().catch(error=>{console.error(error);process.exitCode=1});
