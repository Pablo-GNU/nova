const assert=require('node:assert/strict');
const {mount}=require('../dist/avatar.js');
class Element {
 constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.value='';this.clientWidth=340;this.clientHeight=384;this.offsetHeight=150;}
 addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
 replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){} querySelectorAll(){return []}
}
const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
const e=Object.fromEntries(ids.map(id=>[id,new Element()]));e.bubble.hidden=true;
const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
const view=mount(doc,{});
e.avatar.handlers.click();assert.equal(e.bubble.hidden,false);
view.dispatch({type:'widget-visible'});assert.equal(e.bubble.hidden,true,'tray entry collapses previously open bubble');
view.dispatch({type:'nova-push',payload:{kind:'final',chat_id:'p',text:'Aviso'}});
assert.equal(e.bubble.hidden,true,'late events cannot reopen before click');assert.equal(e.badge.attributes['aria-label'],'1 pendientes');
e.avatar.handlers.click();assert.equal(e.bubble.hidden,false);assert.equal(e.message.textContent,'Aviso');assert.equal(e.badge.hidden,true);

const {connect}=require('../dist/avatar-native.js');
async function pendingSnapshotScenario(clickPending) {
 const elements=Object.fromEntries(ids.map(id=>[id,new Element()]));elements.bubble.hidden=true;
 const document=new Element();document.getElementById=id=>elements[id];document.createElement=()=>new Element();
 const mounted=mount(document,{}), listeners={};
 let release, snapshotCalls=0;
 const snapshot={transcript_version:1,messages:[{role:'assistant',status:'done',chat_id:'snapshot',text:'Snapshot'}]};
 const connecting=connect(mounted,async(type,handler)=>{listeners[type]=handler;},()=>{
  snapshotCalls++;
  return snapshotCalls===1 ? new Promise(resolve=>{release=resolve;}) : Promise.resolve({transcript_version:2,messages:[...snapshot.messages,{role:'assistant',status:'done',origin:'push',chat_id:'late',text:'Aviso tardío'}]});
 });
 while (!release) await new Promise(resolve=>setImmediate(resolve));
 elements.avatar.handlers.click();
 listeners['main-visible']({payload:{}});
 listeners['widget-visible']({payload:{}});
 assert.equal(elements.bubble.hidden,true,'tray visibility collapses synchronously during snapshot');
 listeners['nova-push']({payload:{kind:'final',chat_id:'late',text:'Aviso tardío',version:2}});
 if (clickPending) {elements.avatar.handlers.click();assert.equal(elements.bubble.hidden,false);}
 release(snapshot);
 await connecting;
 assert.equal(elements.bubble.hidden,!clickPending,'snapshot replay respects intentional click');
 if (!clickPending) elements.avatar.handlers.click();
 assert.equal(elements.bubble.hidden,false);
 assert.equal(elements.message.textContent,'Aviso tardío','late unread content survives snapshot refresh');
}
(async()=>{
 await pendingSnapshotScenario(false);
 await pendingSnapshotScenario(true);
 console.log('avatar tray reentry passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
