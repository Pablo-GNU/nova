const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
class Element { constructor(){this.handlers={};this.dataset={};this.classList={toggle(){},add(){},remove(){}};} addEventListener(n,f){this.handlers[n]=f;} querySelector(){return new Element();} }
const ids=['workspace','pairing','fingerprint','endpoint','chat-input','chat-send','chat-stop','chat-form','connection'];
const els=Object.fromEntries(ids.map(id=>[id,new Element()]));
const document=new Element(); document.getElementById=id=>els[id];
const calls=[], events={}, invokes=[];
const Comic=Object.fromEntries(['init','addHistory','setCurrent','clearCurrent','resetConversation','setState','setTheme','relayout','refreshAsks'].map(n=>[n,(...a)=>calls.push([n,...a])]));
const ask={node:'desk',session:'s',question_id:'q',title:'Elige',options:['raw'],attention_id:4};
const question={multi:true,following:[{options:['C'],question:{multi:false}}]};
let failList=false, failAnswer=false;
const window=new Element(); window.SharedStyle=require('../dist/shared-style.js'); window.AvatarGesture=require('../dist/avatar-gesture.js'); window.Comic=Comic;
window.__TAURI__={core:{invoke:async(n,a)=>{invokes.push([n,a]); if(n==='bridge_snapshot') return {pairing:{active:false},'conn-state':{state:'Conectado'},messages:[]}; if(n==='attention_list') { if(failList) throw Error('offline'); return {items:[{id:4,question_id:'q',question,options:['A','B']}]}; } if(n==='answer_ask' && failAnswer) throw Error('Se han contestado 1 de 3');}},event:{listen:async(n,f)=>{events[n]=f;}}};
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/app.js'),'utf8'),{window,document,localStorage:{getItem(){}},setTimeout,clearTimeout,console});
(async()=>{
  await new Promise(r=>setImmediate(r));
  events['nova-push']({payload:{chat_id:'p',kind:'final',text:'Pregunta',asks:[ask]}}); await new Promise(r=>setImmediate(r));
  assert.equal(ask.question,question); assert.deepEqual(ask.options,['A','B']); assert.equal(invokes.filter(([n])=>n==='attention_list').length,1);
  const entry=calls.findLast(([n,a])=>n==='setCurrent'&&a.asks)[1];
  failAnswer=true; await entry.onAnswer(ask,{values:['A'],value:'texto',following:[{values:['C'],value:''}]}); assert.match(ask.error,/Se han contestado 1 de 3/); assert.equal(ask.busy,false); assert.equal(ask.answered,undefined);
  failAnswer=false; await entry.onAnswer(ask,{values:['A'],value:'texto',following:[{values:['C'],value:''}]});
  assert.deepEqual(JSON.parse(JSON.stringify(invokes.find(([n])=>n==='answer_ask')[1])),{node:'desk',session:'s',questionId:'q',attentionId:4,values:['A'],value:'texto',following:[{values:['C'],value:''}]});
  assert.equal(ask.choice,'A, texto\nC'); assert(calls.some(([n,a])=>n==='addHistory'&&a.who==='user'&&a.text==='A, texto\nC'));
  failList=true; const plain={node:'desk',session:'s',question_id:'other',title:'Plain',options:['yes','no'],attention_id:5};
  events['nova-push']({payload:{chat_id:'plain',kind:'final',text:'Plain',asks:[plain]}}); await new Promise(r=>setImmediate(r)); assert.equal(plain.question,undefined);
  events['attention-changed']({payload:{}}); events['attention-changed']({payload:{}}); await new Promise(r=>setImmediate(r)); assert.equal(invokes.filter(([n])=>n==='attention_list').length,3);
  const plainEntry=calls.findLast(([n,a])=>n==='setCurrent'&&a.asks)[1]; await plainEntry.onAnswer(plain,'yes'); assert.equal(plain.choice,'yes');
  console.log('chat enrichment, partial error, questionnaire and plain fallback: passed');
})().catch(e=>{console.error(e);process.exitCode=1;});

// Reuse the comic DOM fixture to exercise node identity and focus on refresh.
const fixture=fs.readFileSync(require('node:path').join(__dirname,'test-ask-render.cjs'),'utf8').split("const ask={title:'Elige'")[0];
vm.runInNewContext(fixture+`
El.prototype.contains=function(node){return this===node || this.children.some(child=>child.contains(node));};
El.prototype.focus=function(){document.activeElement=this;};
let card, sent;
window.QuestionCard={create(doc,{onSubmit}){ const node=new El('section'), input=new El('input'); node.append(input); card={node,input,update(){},setBusy(){},setError(message){this.error=message;},onSubmit}; return card; }};
const ask={attention_id:9,question_id:'q',title:'Card',options:['A'],question:{multi:true}};
comic.setCurrent({text:'Question',asks:[ask],onAnswer:(a,value)=>{sent=[a,value];}});
const original=card.node; card.input.value='draft'; card.input.focus(); comic.refreshAsks();
assert.equal(current.querySelector('.ask-group').children[0],original); assert.equal(card.input.value,'draft'); assert.equal(document.activeElement,card.input);
const answer={values:['A'],value:''}; card.onSubmit(answer); assert.equal(sent[1],answer);
ask.error='Se han contestado 1 de 3'; comic.refreshAsks(); assert.equal(card.error,ask.error);
console.log('comic reuses card and restores focus: passed');
`,{require,__dirname,console});

vm.runInNewContext(fixture+`
let opened, created=0, options;
window.openAttentionItem=id=>opened=id;
window.QuestionCard={create(doc,opts){created++;options=opts;return {node:new El('section'),update(){},setBusy(){},setError(){}};}};
const group={attention_id:7,node:'desk',question_id:'g',title:'G',options:['A'],question:{following:[{question:{},options:['B']}]}};
comic.setCurrent({text:'Question',asks:[group],onAnswer(){}});
assert.equal(created,0); assert.equal(current.querySelector('.ask-group').children[0].textContent,'2 preguntas de desk'); const b=current.querySelector('button'); assert.equal(b.textContent,'Responder las 2 preguntas'); b.click(); assert.equal(opened,7);
comic.setCurrent({text:'Question',asks:[{...group,attention_id:8,question_id:'single',question:{multi:true,descriptions:['desc']}}],onAnswer(){}}); assert.equal(created,1); assert.equal(options.frame,false);
`,{require,__dirname,console});
