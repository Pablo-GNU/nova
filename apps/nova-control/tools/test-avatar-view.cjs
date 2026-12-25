const assert=require('node:assert/strict');
const fs=require('node:fs'),path=require('node:path'),vm=require('node:vm');
const win={addEventListener(){}};
vm.runInNewContext(fs.readFileSync(path.join(__dirname,'../dist/comic.js'),'utf8'),{window:win});
global.window=win;
const {mount}=require('../dist/avatar.js');
class Element {
 constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.clientWidth=340;this.clientHeight=384;this.offsetHeight=150;this.tables=[];}
 addEventListener(t,f){this.handlers[t]=f} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
 replaceChildren(){this.children=[]} append(c){this.children.push(c)} focus(){} querySelectorAll(s){return s==='table'?this.tables:[]}
}
(async()=>{
 const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
 const e=Object.fromEntries(ids.map(id=>[id,new Element()]));e.bubble.hidden=true;
 const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
 const html=fs.readFileSync(path.join(__dirname,'../dist/avatar.html'),'utf8');
 assert.match(html,/<section id="bubble"[^>]*>.*<button id="open-main" type="button" aria-label="Abrir Nova" title="Abrir Nova"/);
 const calls=[];let opened=0;let reject=true;const view=mount(doc,{openMain:async()=>{opened++},resize:async(w,h)=>{calls.push([w,h]);if(reject){reject=false;throw Error('resize failed')}}});
 const wait=()=>new Promise(r=>setTimeout(r,200));
 await wait();assert.deepEqual(calls,[[180,200],[180,200]],'rejected resize retried');
 e.avatar.handlers.click();await wait();assert.deepEqual(calls.at(-1),[340,362]);
 for (const event of [null,{type:'chat-event',payload:{kind:'delta',text:'Hola'}},{type:'nova-push',payload:{kind:'final',text:'Atención',asks:[{attention_id:1,options:['sí']}]}},{type:'chat-event',payload:{kind:'final',text:'largo '.repeat(200)}},{type:'chat-event',payload:{kind:'final',text:'| A | B |\n| --- | --- |\n| 1 | 2 |'}}]) {
   if(event)view.dispatch(event);
   assert.equal(e.bubble.hidden,false);assert.equal(typeof e['open-main'].handlers.click,'function');
   await e['open-main'].handlers.click();
 }
 assert.equal(opened,5);
 e.message.tables=[{scrollWidth:400,style:{}}];
 view.dispatch({type:'chat-event',payload:{kind:'final',text:'| Nodo | Estado |\n| --- | --- |\n| uno | **ok** |'}});
 assert.match(e.message.innerHTML,/<table>.*<strong>ok<\/strong>.*<\/table>/);
 await wait();assert.deepEqual(calls.at(-1),[452,362]);
 e.message.tables=[{scrollWidth:900,style:{}}];view.dispatch({type:'chat-event',payload:{kind:'final',text:'large table'}});await wait();assert.deepEqual(calls.at(-1),[580,362]);
 e.message.tables=[]; Object.assign(e.message,{scrollTop:0,scrollHeight:100,clientHeight:20});
 view.dispatch({type:'chat-event',payload:{kind:'delta',chat_id:1,text:'first'}});
 assert.equal(e.message.scrollTop,100,'first delta follows bottom');
 e.message.scrollHeight=120;view.dispatch({type:'chat-event',payload:{kind:'delta',chat_id:1,text:' second'}});
 assert.equal(e.message.scrollTop,120,'growth follows bottom');
 e.message.scrollTop=30;e.message.handlers.scroll({currentTarget:e.message});e.message.scrollHeight=150;
 view.dispatch({type:'chat-event',payload:{kind:'delta',chat_id:1,text:' third'}});
 assert.equal(e.message.scrollTop,30,'manual scroll up preserved');
 e.input.value='borrador'; const gestureBeforeStyle=e.stage.dataset.state;
 view.dispatch({type:'style-changed',payload:{avatar:'gentleman'}});
 assert.equal(e.gentle.hidden,false); assert.equal(e.pablo.hidden,true);
 assert.equal(e.message.scrollTop,30); assert.equal(e.input.value,'borrador');
 assert.equal(e.stage.dataset.state,gestureBeforeStyle, 'style preserves ongoing gesture');
 e.message.scrollTop=127;e.message.handlers.scroll({currentTarget:e.message});e.message.scrollHeight=180;
 view.dispatch({type:'chat-event',payload:{kind:'delta',chat_id:1,text:' fourth'}});
 assert.equal(e.message.scrollTop,180,'return to bottom resumes following');
 const css=fs.readFileSync(path.join(__dirname,'../dist/avatar.css'),'utf8');
 assert.match(css,/input\{[^}]*border:3px solid var\(--ink\)[^}]*box-shadow:3px 3px 0 var\(--ink\)[^}]*font:700 15px\/20px system-ui/);
 assert.match(css,/input:focus-visible\{[^}]*outline:3px solid var\(--accent\)/);
 assert.match(css,/#message\{[^}]*overflow-x:hidden/);
 assert.match(css,/#message table\{[^}]*table-layout:auto/);
 assert.match(css,/#message th,#message td\{[^}]*padding:3px 6px/);
 assert.match(css,/#message th,#message td\{[^}]*overflow-wrap:break-word/);
 assert.match(css,/#message th,#message td\{[^}]*word-break:normal/);
 assert.match(css,/#message th\{[^}]*text-align:center/);
 assert.doesNotMatch(css,/#message table\{[^}]*white-space:nowrap/);
 e.message.tables=[];view.dispatch({type:'chat-event',payload:{kind:'final',text:'plain'}});await wait();assert.deepEqual(calls.at(-1),[340,362]);
 e.avatar.handlers.click();await wait();assert.deepEqual(calls.at(-1),[180,200]);
 view.dispatch({type:'attention-changed',payload:{item:{id:1,resolved_at:1}}});
 view.dispatch({type:'presence',active:true});await wait();assert.deepEqual(calls.at(-1),[180,264]);
 console.log('avatar markdown, table sizing and resize retry passed');
})().catch(e=>{console.error(e);process.exitCode=1});
