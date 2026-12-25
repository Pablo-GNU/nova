const assert = require('node:assert/strict');
const {mount} = require('../dist/avatar.js');
class Element {
  constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.disabled=false;this.value='';this.clientWidth=180;this.clientHeight=264;this.offsetHeight=150;}
  addEventListener(type,fn){this.handlers[type]=fn} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
  replaceChildren(){this.children=[]} append(child){this.children.push(child)} focus(){} querySelectorAll(){return []}
}
(async()=>{
  const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main','avatar-status'];
  const e=Object.fromEntries(ids.map(id=>[id,new Element()])); e.bubble.hidden=false;
  const doc=new Element(); doc.getElementById=id=>e[id]; doc.createElement=()=>new Element();
  let resolveSend; const view=mount(doc,{send:()=>new Promise(resolve=>{resolveSend=resolve;})});
  const dispatch=(kind,extra={})=>view.dispatch({type:'chat-event',payload:{chat_id:'remote',kind,...extra}});
  const state=expected=>assert.equal(view.getState().state,expected);
  e.input.value='Hola'; const submitted=e.form.handlers.submit({preventDefault(){}}); state('thinking');
  assert.equal(e['avatar-status'].textContent,'Nova está pensando'); resolveSend('own'); await submitted;
  dispatch('started'); state('thinking');
  dispatch('delta',{text:'Hola'}); state('speaking'); assert.equal(e['avatar-status'].textContent,'Nova está hablando');
  dispatch('tool'); state('thinking'); dispatch('delta',{text:' de nuevo'}); state('speaking');
  view.dispatch({type:'voice-state',payload:{state:'speaking'}}); dispatch('final',{text:'Hola de nuevo'}); state('speaking');
  view.dispatch({type:'voice-state',payload:{state:'idle'}}); state('idle');
  for(const kind of ['error','cancelled','final']) {dispatch('started'); state('thinking'); dispatch(kind,{text:'',message:'falló'}); state('idle');}
  e.bubble.hidden=true; e.input.value='draft'; dispatch('started'); dispatch('delta',{text:'reply'}); dispatch('final',{text:'reply'});
  assert.notEqual(view.getState().state,'speaking','a deferred final stops speaking');
  e.input.value=''; e.bubble.hidden=false;
  dispatch('started'); view.dispatch({type:'conn-state',payload:{state:'Desconectado'}});
  assert(!['thinking','speaking'].includes(view.getState().state));
  console.log('companion lifecycle passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
