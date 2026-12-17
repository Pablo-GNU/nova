const assert=require('node:assert/strict');
const fs=require('node:fs'),vm=require('node:vm');
const win={addEventListener(){}};
vm.runInNewContext(fs.readFileSync('apps/nova-control/dist/comic.js','utf8'),{window:win});
global.window=win;
const {mount}=require('../dist/avatar.js');
class Element {
 constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.clientWidth=340;this.clientHeight=384;this.offsetHeight=150;}
 addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
 replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){}
}
(async()=>{
 const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form'];
 const e=Object.fromEntries(ids.map(id=>[id,new Element()]));e.bubble.hidden=true;
 const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
 const calls=[];const view=mount(doc,{resize:async(w,h)=>calls.push([w,h])});
 const wait=()=>new Promise(r=>setTimeout(r,60));
 await wait();assert.deepEqual(calls,[[180,190]]);
 view.dispatch({type:'chat-event',payload:{kind:'final',text:'| Nodo | Estado |\n| --- | --- |\n| uno | **ok** |'}});
 assert.match(e.message.innerHTML,/<table>.*<strong>ok<\/strong>.*<\/table>/);
 await wait();assert.equal(calls.length,1);
 e.avatar.handlers.click();await wait();assert.deepEqual(calls.at(-1),[340,362]);
 assert.match(e.tail.attributes.d,/H 260 L 240 176 L 220 147/);
 const css=fs.readFileSync('apps/nova-control/dist/avatar.css','utf8');
 assert.match(css,/#message\{flex:0 1 auto;max-height:10\.8em;line-height:1\.35\}/);
 assert.match(css,/\.balloon\{max-height:268px/);
 view.dispatch({type:'chat-event',payload:{kind:'final',text:'unchanged size'}});await wait();assert.equal(calls.length,2);
 e.avatar.handlers.click();await wait();assert.deepEqual(calls.at(-1),[180,190]);
 view.dispatch({type:'presence',active:true});await wait();assert.deepEqual(calls.at(-1),[180,264]);
 console.log('avatar markdown and debounced content sizing passed');
})().catch(e=>{console.error(e);process.exitCode=1});
