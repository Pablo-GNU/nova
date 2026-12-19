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
let drags=0; const view=mount(doc,{startDragging(){drags++;return Promise.resolve()}});
const down=(id=1,button=0)=>e.avatar.handlers.pointerdown({pointerId:id,button,isPrimary:true,clientX:0,clientY:0});
const move=(x,id=1)=>doc.handlers.pointermove({pointerId:id,clientX:x,clientY:0});
const up=(id=1)=>doc.handlers.pointerup({pointerId:id});
const click=(detail=1)=>e.avatar.handlers.click({detail,preventDefault(){},stopPropagation(){}});
down();move(3);up();click();assert.equal(drags,0);assert.equal(e.bubble.hidden,false,'ordinary click opens');
view.dispatch({type:'widget-visible'});down();move(20);move(30);assert.equal(drags,1);up();click();assert.equal(e.bubble.hidden,true,'drag release must not open');
down();up();click();assert.equal(e.bubble.hidden,false,'next click works');
down();move(20);up();click(0);assert.equal(e.bubble.hidden,true,'keyboard activation works after drag');
down();doc.handlers.pointercancel({pointerId:1});move(20);assert.equal(drags,2,'cancel prevents dragging');
down(1,2);move(20);assert.equal(drags,2,'secondary button cannot drag');
console.log('avatar gesture passed');
