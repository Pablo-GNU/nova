const assert=require('node:assert/strict');
const {mount}=require('../dist/avatar.js');
class Element {
 constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.value='';this.clientWidth=340;this.clientHeight=384;this.offsetHeight=150;}
 addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
 replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){} querySelectorAll(){return []}
}
function setup(){
 const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
 const e=Object.fromEntries(ids.map(id=>[id,new Element()]));e.bubble.hidden=true;const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
 return {e,doc,view:mount(doc,{send:async()=>{},openMain:async()=>{}})};
}
const push=(view,id,text,kind='final')=>view.dispatch({type:'nova-push',payload:{kind,chat_id:id,text}});
const tests={
 unread(){const {e,view}=setup();push(view,'p','Aviso');assert.equal(e.bubble.hidden,false);assert.equal(e.message.textContent,'Aviso');assert.equal(e.stage.dataset.state,'attention');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');e.avatar.handlers.click();e.avatar.handlers.click();assert.equal(e.badge.hidden,true);},
 focusedEmpty(){const {e,doc,view}=setup();e.bubble.hidden=false;doc.activeElement=e.input;push(view,'p','Aviso');assert.equal(e.message.textContent,'Aviso');},
 fifo(){const {e,view}=setup();e.bubble.hidden=false;e.input.value='draft';push(view,'p','Primero');push(view,'q','Segundo');assert.equal(e.badge.attributes['aria-label'],'2 pendientes');e.input.value='';e.avatar.handlers.click();e.avatar.handlers.click();assert.equal(e.message.textContent,'Primero');e.avatar.handlers.click();e.avatar.handlers.click();assert.equal(e.message.textContent,'Segundo');},
 draft(){const {e,view}=setup();e.bubble.hidden=false;view.dispatch({type:'chat-event',payload:{kind:'final',text:'Conversación'}});e.bubble.hidden=false;e.input.value='borrador';push(view,'p','Aviso');assert.equal(e.message.textContent,'Conversación');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');},
 streaming(){const {e,view}=setup();e.bubble.hidden=false;view.dispatch({type:'chat-event',payload:{kind:'delta',chat_id:'c',text:'respuesta'}});push(view,'p','Aviso','delta');push(view,'p','Aviso');assert.equal(e.message.textContent,'respuesta');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');view.dispatch({type:'chat-event',payload:{kind:'final',chat_id:'c',text:'respuesta final'}});assert.equal(e.message.textContent,'Aviso');},
 questionWhileTyping(){const {e,doc,view}=setup();e.bubble.hidden=false;view.dispatch({type:'chat-event',payload:{kind:'final',text:'Conversación'}});e.bubble.hidden=false;doc.activeElement=e.input;e.input.value='draft';view.dispatch({type:'nova-push',payload:{kind:'final',chat_id:'q',text:'Elige',asks:[{attention_id:7,options:['sí','no']}]}});assert.equal(e.message.textContent,'Conversación');assert.deepEqual(e.choices.children,[]);assert.equal(e.badge.attributes['aria-label'],'1 pendientes');doc.activeElement=null;e.avatar.handlers.click();e.avatar.handlers.click();assert.equal(e.message.textContent,'Elige');assert.deepEqual(e.choices.children.map(x=>x.textContent),['sí','no']);},
 clearMain(){const {e,view}=setup();push(view,'p','Aviso');assert.equal(e.badge.hidden,false);view.dispatch({type:'main-visible'});assert.equal(e.badge.hidden,true);}
};
let failures=0;for(const [name,test] of Object.entries(tests)){try{test();console.log(name+' passed')}catch(error){failures++;console.error(name,error.message)}}if(failures)process.exitCode=1;
