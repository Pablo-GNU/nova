const assert = require('node:assert/strict');
const {mount} = require('../dist/avatar.js');
class Element {
  constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.disabled=false;this.value='';this.clientWidth=340;this.clientHeight=384;this.offsetHeight=150;}
  addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
  replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){} querySelectorAll(){return []}
}
(async()=>{
  const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
  const e=Object.fromEntries(ids.map(id=>[id,new Element()]));e.bubble.hidden=true;
  const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
  const storageHandlers={}; let theme='linux-1';
  global.window={addEventListener:(type,fn)=>{storageHandlers[type]=fn;}};
  global.localStorage={getItem:()=>theme};
  const calls=[];const view=mount(doc,{send:async text=>{calls.push(text);return String(calls.length)}});
  const dispatch=payload=>view.dispatch({type:'chat-event',payload});
  const send=async text=>{e.input.value=text;await e.form.handlers.submit({preventDefault(){}})};
  await send('uno');
  dispatch({kind:'started',chat_id:'1',version:1,messages:[{role:'user',chat_id:'1',text:'uno'}]});
  assert.equal(view.getState().state,'thinking','a started request is thinking before the first reply text');
  theme='gentleman'; storageHandlers.storage({key:'nova.avatar'});
  assert.equal(view.getState().state,'thinking','changing the character preserves thinking');
  assert.equal(e.gentle.hidden,false); assert.equal(e.pablo.hidden,true);
  dispatch({kind:'delta',chat_id:'1',version:2,text:'Hola',messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'Hola'}]});
  assert.equal(e.input.disabled,false);await send('dos');assert.deepEqual(calls,['uno','dos']);
  dispatch({kind:'queued',chat_id:'2',version:3,position:1,messages:[{role:'user',chat_id:'1',text:'uno'},{role:'assistant',chat_id:'1',text:'Hola'},{role:'user',chat_id:'2',text:'dos'}]});
  assert(e.form.children.some(c=>c.textContent==='⏳ en cola (1)'));
  dispatch({kind:'started',chat_id:'2',version:4});
  assert(!e.form.children.some(c=>c.textContent==='⏳ en cola (1)'));
  dispatch({kind:'delta',chat_id:'remote',version:5,text:'Remoto',messages:[{role:'user',chat_id:'remote',text:'otro'},{role:'assistant',chat_id:'remote',text:'Remoto'}]});
  assert.equal(e.bubble.hidden,true);e.avatar.handlers.click();assert.equal(e.message.textContent,'Remoto');
  dispatch({kind:'delta',chat_id:'remote',version:5,text:'duplicado'});assert.equal(e.message.textContent,'Remoto');
  dispatch({kind:'final',chat_id:'remote',version:6,text:'Respuesta final'});assert.equal(e.message.textContent,'Respuesta final');
  dispatch({kind:'queued',chat_id:'2',version:7,position:2});assert.equal(e.form.children[0].textContent,'⏳ en cola (2)');
  dispatch({kind:'error',chat_id:'2',version:8,message:'falló'});assert.equal(e.form.children[0].textContent,'');
  dispatch({kind:'queued',chat_id:'2',version:9,position:1});
  dispatch({kind:'final',chat_id:'2',version:10,text:'fin'});assert.equal(e.form.children[0].textContent,'');
  view.dispatch({type:'conn-state',payload:{state:'Desconectado'}});assert.equal(e.input.disabled,true);
  view.dispatch({type:'conn-state',payload:{state:'Conectado'}});assert.equal(e.input.disabled,false);
  view.dispatch({type:'pairing',payload:{active:true}});assert.equal(e.input.disabled,true);
  view.dispatch({type:'pairing',payload:{active:false}});assert.equal(e.input.disabled,false);
  console.log('avatar shared turns passed');
})().catch(error=>{console.error(error);process.exitCode=1});
