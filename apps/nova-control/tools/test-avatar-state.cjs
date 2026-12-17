const assert = require('node:assert/strict');
const { reduceAvatar, createController, stateLabel, mount } = require('../dist/avatar.js');
assert.equal(stateLabel('attention'),'Nova · Atención');
assert.equal(stateLabel('speaking'),'Nova · Respondiendo');
assert.equal(stateLabel('thinking'),'Nova · Pensando');
assert.equal(stateLabel('idle'),'Nova · Reposo');
let s = reduceAvatar(undefined, {type:'presence', active:true});
assert.equal(s.state,'thinking');
s = reduceAvatar(s,{type:'chat-event',payload:{kind:'delta',text:'Hola'}});
assert.equal(s.state,'speaking'); assert.equal(s.lastMessage,'Hola');
s = reduceAvatar(s,{type:'chat-event',payload:{kind:'final',text:'Hola mundo'}});
assert.equal(s.state,'idle'); assert.equal(s.lastMessage,'Hola mundo');
const ask={node:'n',session:'s',question_id:'q',attention_id:1,options:['rojo','azul']};
s = reduceAvatar(s,{type:'nova-push',payload:{chat_id:'p',kind:'final',text:'Elige',asks:[ask]}});
assert.equal(s.state,'attention'); assert.equal(s.badgeCount,1); assert.equal(s.asks.length,1);
s = reduceAvatar(s,{type:'nova-push',payload:{chat_id:'p2',kind:'final',text:'Otro'}});
assert.equal(s.badgeCount,1);
s = reduceAvatar(s,{type:'attention-changed',payload:{item:{id:1,resolved_at:1}}});
assert.equal(s.badgeCount,0); assert.equal(s.state,'idle');
class Element {
 constructor(){this.handlers={};this.style={};this.dataset={};this.attributes={};this.classList={toggle(){}};this.children=[];this.hidden=false;this.clientWidth=1280;this.clientHeight=720;this.offsetHeight=150;}
 addEventListener(type,fn){this.handlers[type]=fn} setAttribute(k,v){this.attributes[k]=v} removeAttribute(k){delete this.attributes[k]}
 replaceChildren(){this.children=[]} append(child){this.children.push(child)} focus(){} querySelectorAll(){return []}
}
const ids=['stage','avatar','bubble','message','choices','badge','input','feedback','pablo','gentle','tail','tails','attention-icon','bubble-title','form','open-main'];
const elements=Object.fromEntries(ids.map(id=>[id,new Element()]));elements.bubble.hidden=true;elements.tails.setAttribute('hidden','');
const doc=new Element();doc.getElementById=id=>elements[id];doc.createElement=()=>new Element();
const view=mount(doc,{send:async()=>{},answer:async()=>{},resolve:async()=>{}});
view.dispatch({type:'nova-push',payload:{kind:'final',text:'Elige',asks:[ask]}});
assert.equal(elements['bubble-title'].textContent,'Nova · Atención');assert.match(elements.badge.innerHTML,/<rect/);assert.equal(elements.badge.attributes['aria-label'],'1 pendientes');
const answered={node:'n',session:'s',question_id:'answered',attention_id:2,options:['yes','no'],answered:true,choice:'yes'};
view.dispatch({type:'nova-push',payload:{kind:'final',text:'Question',asks:[answered]}});
assert.deepEqual(elements.choices.children.slice(-2).map(e=>e.textContent),['Respuesta: yes','Reintentar resolución']);
assert.equal(elements.choices.children.slice(-2)[0].type, undefined);
assert.equal(elements.bubble.hidden,false);assert.equal('hidden' in elements.tails.attributes,false);assert.match(elements.tail.attributes.d,/^M /);assert.equal(elements.bubble.style.width,'320px');
elements.avatar.handlers.click();assert.equal(elements.bubble.hidden,true);assert('hidden' in elements.tails.attributes);
elements.avatar.handlers.click();assert.equal(elements.bubble.hidden,false);assert.equal('hidden' in elements.tails.attributes,false);
(async()=>{let calls=[];let fail=true;const c=createController({send:async x=>calls.push(['send',x]),answer:async(a,x)=>calls.push(['answer',x]),resolve:async()=>{calls.push(['resolve']);if(fail)throw Error('offline')}});
await c.send('hola'); try{await c.answer(ask,'azul')}catch{} fail=false;await c.answer(ask,'azul');await c.answer(ask,'azul');
assert.deepEqual(calls.map(x=>x[0]),['send','answer','resolve','resolve']);
console.log('avatar state and transport passed');})().catch(e=>{console.error(e);process.exitCode=1});
