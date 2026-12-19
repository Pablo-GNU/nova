const assert = require('node:assert/strict');
const {mount: mountAvatar} = require('../dist/avatar.js');
const {mount: mountAttention} = require('../dist/attention.js');
class Element {
  constructor(){this.handlers={};this.style={};this.dataset={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.clientWidth=380;this.clientHeight=480;this.offsetHeight=150;}
  addEventListener(type, cb){this.handlers[type]=cb;} setAttribute(){} removeAttribute(){} replaceChildren(){this.children=[];} append(...c){this.children.push(...c);} focus(){} querySelectorAll(){return [];}
}
(async()=>{
  const listeners={};
  global.window={addEventListener(type,cb){listeners[type]=cb;}};
  const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main','attention-badge','attention-dialog','attention-close','attention-items','attention-status'];
  const e=Object.fromEntries(ids.map(id=>[id,new Element()]));e.bubble.hidden=true;e['attention-dialog'].hidden=true;
  const doc=new Element();doc.getElementById=id=>e[id];doc.createElement=()=>new Element();
  const sizes=[]; let resized;
  const modalResized=new Promise(resolve=>{resized=resolve;});
  mountAvatar(doc,{resize:async(w,h)=>{sizes.push([w,h]);if(w===380 && h===480) resized();}});
  const events={};
  await mountAttention(doc,{list:async()=>({items:[{id:1,kind:'needs_you',node:'n',session:'s',detail:'question',options:['yes']}]}),answer:async()=>{}},async(type,cb)=>{events[type]=cb;},{onOpen(open){listeners['attention-modal']({detail:{open}});}});
  e['attention-badge'].handlers.click();
  assert.equal(e['attention-dialog'].hidden,false);
  assert.equal(e.bubble.hidden,true,'notification badge must not open conversation bubble');
  await modalResized;assert.deepEqual(sizes.at(-1),[380,480]);
  events['attention-changed']({payload:{resolved_ids:[1]}});
  assert.equal(e['attention-badge'].hidden,true);assert.equal(e['attention-dialog'].hidden,false);
  e['attention-close'].handlers.click();assert.equal(e['attention-dialog'].hidden,true);assert.equal(e.bubble.hidden,true);
  console.log('widget attention opens modal without conversation passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
