const assert=require('node:assert/strict');
const {mount}=require('../dist/avatar.js');
class Element {
 constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.value='';this.clientWidth=340;this.clientHeight=384;this.offsetHeight=150;}
 addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
 replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){} querySelectorAll(){return []}
}
function setup(){
 const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
 const e=Object.fromEntries(ids.map(id=>[id,new Element()]));e.bubble.hidden=true;
 const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
 const view=mount(doc,{send:async()=> 'own',openMain:async()=>{}});
 return {e,dispatch:payload=>view.dispatch({type:'chat-event',payload})};
}
(async()=>{
 for(const own of [true,false]) {
  const {e,dispatch}=setup();
  if(own){e.input.value='hola';await e.form.handlers.submit({preventDefault(){}});}
  const id=own?'own':'remote';
  dispatch({kind:'delta',chat_id:id,text:'parcial'});assert.equal(e.bubble.hidden,true);assert.equal(e.badge.hidden,true);
  dispatch({kind:'final',chat_id:id,text:'respuesta'});assert.equal(e.bubble.hidden,false);assert.equal(e.message.textContent,'respuesta');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');assert.equal(e.stage.dataset.state,'attention');
  e.avatar.handlers.click();e.avatar.handlers.click();assert.equal(e.badge.hidden,true);
 }
 {
  const {e,dispatch}=setup();e.input.value='borrador';dispatch({kind:'final',chat_id:'remote',text:'espera'});
  assert.equal(e.bubble.hidden,true);assert.equal(e.badge.attributes['aria-label'],'1 pendientes');assert.notEqual(e.message.textContent,'espera');
  e.input.value='';e.input.handlers.input();assert.equal(e.bubble.hidden,false);assert.equal(e.message.textContent,'espera');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');
 }
 {
  const {e,dispatch}=setup();e.bubble.hidden=false;dispatch({kind:'final',chat_id:'remote',text:'visible'});assert.equal(e.message.textContent,'visible');assert.equal(e.badge.hidden,true);
 }
 {
  const {e,dispatch}=setup();dispatch({kind:'error',chat_id:'remote',message:'falló'});assert.equal(e.bubble.hidden,false);assert.equal(e.message.textContent,'falló');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');
 }
 {
  const {e,dispatch}=setup();dispatch({kind:'delta',chat_id:'other',text:'stream'});dispatch({kind:'final',chat_id:'remote',text:'espera'});assert.equal(e.bubble.hidden,true);assert.equal(e.badge.attributes['aria-label'],'1 pendientes');dispatch({kind:'final',chat_id:'other',text:'listo'});assert.equal(e.bubble.hidden,false);assert.equal(e.message.textContent,'espera');
 }
 console.log('avatar reply unread passed');
})().catch(error=>{console.error(error);process.exitCode=1});
