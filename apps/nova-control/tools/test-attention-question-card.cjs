const {test} = require('node:test');
const assert = require('node:assert/strict');
const {mount} = require('../dist/attention.js');
const QuestionCard = require('../dist/question-card.js');
class Element {
  constructor(tag='') { this.tag=tag; this.children=[]; this.handlers={}; this.attrs={}; this.value=''; this.textContent=''; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children=nodes; }
  setAttribute(k,v) { this.attrs[k]=String(v); }
  addEventListener(k,v) { this.handlers[k]=v; }
  focus() {}
}
const all = n => [n,...n.children.flatMap(all)];
const button = (n,s) => all(n).find(x=>x.tag==='button' && all(x).some(y=>y.textContent===s));
const click = n => { assert(n); n.handlers.click({preventDefault(){}}); };
async function setup(items, answer=async()=>{}, card=QuestionCard) {
  global.window=card ? {QuestionCard:card} : {};
  const ids=['attention-badge','attention-dialog','attention-close','attention-items','attention-status'];
  const els=Object.fromEntries(ids.map(id=>[id,new Element()]));
  const doc={getElementById:id=>els[id],createElement:tag=>new Element(tag),addEventListener(){}};
  const view=await mount(doc,{list:async()=>({items}),answer},async()=>{});
  return {view,root:els['attention-items']};
}
const multi = {id:1,question_id:'q',kind:'needs_you',detail:'Pregunta',options:['A','B','C'],question:{multi:true,free_text:true}};
test('multi card preserves selection and text on refresh and sends object',async()=>{
  const sent=[]; const {view,root}=await setup([multi],async(...args)=>sent.push(args));
  click(button(root,'A')); click(button(root,'Añadir otra respuesta'));
  const input=all(root).find(n=>n.tag==='input'); input.value='extra'; input.handlers.input();
  await view.refresh();
  assert.equal(button(root,'A').attrs['aria-checked'],'true'); assert.equal(all(root).find(n=>n.tag==='input').value,'extra');
  click(button(root,'Responder · 1')); await new Promise(setImmediate);
  assert.deepEqual(sent,[[1,{values:['A'],value:'extra'}]]);
});
test('legacy option sends string',async()=>{
  const sent=[]; const {root}=await setup([{id:2,kind:'needs_you',options:['Sí','No']}],async(...args)=>sent.push(args));
  click(button(root,'Sí')); await new Promise(setImmediate); assert.deepEqual(sent,[[2,'Sí']]);
});
test('questionnaire submits all three answers',async()=>{
  const sent=[];
  const item={id:3,session:'agent',question_id:'group',kind:'needs_you',options:['A','B'],question:{multi:true,following:[{options:['C','D'],question:{}},{options:['E','F'],question:{}}]}};
  const {root}=await setup([item],async(...args)=>sent.push(args));
  click(button(root,'A')); click(button(root,'C')); click(button(root,'E')); click(button(root,'Responder'));
  await new Promise(setImmediate);
  assert.deepEqual(sent,[[3,{values:['A'],value:'',following:[{values:['C'],value:''},{values:['E'],value:''}]}]]);
});
test('Nova approval uses previous buttons and sends a string',async()=>{
  const sent=[]; const {root}=await setup([{id:4,session:'nova.schedule.confirm:1',question_id:'q',kind:'needs_you',options:['Sí','No']}],async(...args)=>sent.push(args));
  assert.equal(button(root,'Sí').className,'comic-button'); click(button(root,'Sí')); await new Promise(setImmediate);
  assert.deepEqual(sent,[[4,'Sí']]);
});
test('agent question falls back to previous buttons without QuestionCard',async()=>{
  const sent=[]; const {root}=await setup([{id:5,session:'agent',question_id:'q',kind:'needs_you',options:['Sí','No']}],async(...args)=>sent.push(args),null);
  assert.equal(button(root,'Sí').className,'comic-button'); click(button(root,'Sí')); await new Promise(setImmediate);
  assert.deepEqual(sent,[[5,'Sí']]);
});
test('answer error appears in card',async()=>{
  const {root}=await setup([multi],async()=>{throw new Error('Falló');});
  click(button(root,'A')); click(button(root,'Responder · 1')); await new Promise(setImmediate);
  assert(all(root).some(n=>n.textContent.includes('Falló')));
});
