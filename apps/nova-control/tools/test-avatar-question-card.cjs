const assert=require('node:assert/strict');
const {mount}=require('../dist/avatar.js');
const {createTransport}=require('../dist/avatar-native.js');
class Element {
 constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.clientWidth=0;this.clientHeight=0;}
 addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
 replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){} querySelectorAll(){return []} click(){if(this.handlers.click)this.handlers.click({});}
}
function setup(invoke){
 const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','attention-badge','bubble-title','form','open-main'];
 const e=Object.fromEntries(ids.map(id=>[id,new Element()]));e.bubble.hidden=true;
 const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
 let opened=0, target; global.window={openAttentionItem:id=>{target=id;},addEventListener(){}};e['attention-badge'].addEventListener('click',()=>opened++);
 const view=mount(doc,createTransport(invoke,()=>{}));
 return {e,view,opened:()=>opened,target:()=>target};
}
const tick=()=>new Promise(resolve=>setImmediate(resolve));
const ask=(id,options=['A','B'])=>({node:'n',session:'s',question_id:'q'+id,attention_id:id,title:'Pregunta '+id,options});
function push(view,asks){view.dispatch({type:'nova-push',payload:{kind:'final',asks}});}
(async()=>{
 let calls=[];let items=[];
 const x=setup(async(name)=>{calls.push(name);if(name==='attention_list')return {items};});
 items=[{id:1,question_id:'q1',question:{multi:false,descriptions:[],following:[]}}];
 push(x.view,[ask(1)]);await tick();
 assert.deepEqual(x.e.choices.children.map(c=>c.textContent),['A','B']);
 assert.deepEqual(calls,['attention_list']);
 items=[{id:2,question_id:'wrong',question:{multi:false}},{id:2,question_id:'q2',question:{multi:true}},{id:3,question_id:'q3',question:{following:[{}]}},{id:4,question_id:'q4',question:{descriptions:[null,'detalle']}}];
 push(x.view,[ask(2),ask(3),ask(4)]);await tick();
 assert.deepEqual(x.e.choices.children.map(c=>c.textContent),['A','B','Pregunta 2','Responder…','Pregunta 3','Responder…','Pregunta 4','Responder…']);
 assert.deepEqual(calls,['attention_list','attention_list']);
 x.e.choices.children[3].click();assert.equal(x.target(),2);assert.equal(x.opened(),0);
 x.view.dispatch({type:'attention-changed',payload:{item:{id:2,resolved_at:1}}});
 assert.deepEqual(x.e.choices.children.map(c=>c.textContent),['A','B','Pregunta 3','Responder…','Pregunta 4','Responder…']);
 const y=setup(async()=>{throw Error('offline')});
 push(y.view,[ask(5),ask(6,['[ ] A','[x] B','Done'])]);
 assert.deepEqual(y.e.choices.children.map(c=>c.textContent),['A','B','Pregunta 6','Responder…']);
 await tick();assert.deepEqual(y.e.choices.children.map(c=>c.textContent),['A','B','Pregunta 6','Responder…']);
 console.log('avatar question cards passed');
})().catch(error=>{console.error(error);process.exitCode=1});
