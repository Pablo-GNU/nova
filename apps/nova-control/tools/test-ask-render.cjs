const assert=require('node:assert/strict'),fs=require('node:fs'),vm=require('node:vm');
class El {
 constructor(tag='div'){this.tag=tag;this.children=[];this.handlers={};this.dataset={};this.attrs={};this.className='';this.style={};this.scrollHeight=0;this.clientHeight=0;this.classList={toggle:(n,on)=>{let s=new Set(this.className.split(/\s+/).filter(Boolean));on?s.add(n):s.delete(n);this.className=[...s].join(' ');},add(){},remove(){},contains:n=>this.className.split(/\s+/).includes(n)};}
 get childNodes(){return this.children;} get isConnected(){return !!this.parent;}
 append(...nodes){for(const n of nodes){if(n.parent)n.remove();n.parent=this;this.children.push(n);}} prepend(n){if(n.parent)n.remove();n.parent=this;this.children.unshift(n);} remove(){if(this.parent){this.parent.children=this.parent.children.filter(x=>x!==this);this.parent=null;}}
 addEventListener(n,f){this.handlers[n]=f;} click(){if(!this.disabled)this.handlers.click?.({});} setAttribute(n,v){this.attrs[n]=v;if(n==='class')this.className=v;} getBoundingClientRect(){return {width:0,height:0,top:0,bottom:0,left:0,right:0};} getClientRects(){return [];} closest(){return null;} scrollIntoView(){this.jumped=true;}
 querySelector(s){if(s===':scope > span')return this.children.find(x=>x.tag==='span')||null;return this.querySelectorAll(s)[0]||null;}
 querySelectorAll(s){if(s.includes(',')||s.includes(' ')||s.includes(':'))return [];const found=[];const walk=e=>{for(const c of e.children){if(s.startsWith('.')?c.className.split(/\s+/).includes(s.slice(1)):c.tag===s)found.push(c);walk(c);}};walk(this);return found;}
}
const frame=new El(),history=new El(),stage=new El(),current=new El(),span=new El('span'),art=new El(),input=new El('textarea');history.className='history-scroll';stage.className='stage';current.className='nova-line';art.className='art';input.className='input';current.append(span);stage.append(current);frame.append(history,stage,art,input);const baseQuery=frame.querySelector.bind(frame);frame.querySelector=s=>s==='.composer .input'?input:baseQuery(s);
const document={createElement:t=>new El(t),createElementNS:(_,t)=>new El(t),querySelectorAll:()=>[],body:new El()};const window={};const getComputedStyle=()=>({overflowY:'hidden',scrollbarWidth:'none',lineHeight:'0',paddingTop:'0',paddingBottom:'0'});
vm.runInNewContext(fs.readFileSync(require('node:path').join(__dirname,'../dist/comic.js'),'utf8'),{window,document,getComputedStyle,ResizeObserver:class{observe(){} disconnect(){}}});
const comic=window.Comic;comic.init(frame);
const ask={title:'Elige',options:['perro','gato']};let selected;const onAnswer=(a,v)=>{selected=[a,v];};
comic.setCurrent({text:'Pregunta',asks:[ask],onAnswer});let chip=frame.querySelector('.ask-chip');assert.equal(chip.textContent,'⚑ 1');assert.equal(current.querySelectorAll('.choice').length,2);current.querySelectorAll('.choice')[1].click();assert.equal(selected[1],'gato');
comic.addHistory({who:'nova',text:'Pregunta',asks:[ask],onAnswer});comic.setCurrent({text:'Otro ping'});const old=history.querySelector('.history-item');assert(old.classList.contains('has-asks'));assert.equal(chip.textContent,'⚑ 1');chip.click();assert(old.jumped,'chip jumps to archived ask');ask.error='sin conexión';comic.refreshAsks();assert.equal(old.querySelector('.ask-error').textContent,'sin conexión');assert.equal(old.querySelectorAll('.choice').length,2);ask.resolved=true;comic.refreshAsks();assert(chip.hidden);assert.equal(old.querySelectorAll('.choice').length,0);
const a={title:'A',options:['a']},b={title:'B',options:['b']};
comic.setCurrent({text:'Dos preguntas',asks:[a,b],onAnswer});
const titles=()=>current.querySelectorAll('.ask-group').map(group=>group.children[0].textContent);
assert.equal(comic.navigateQuestions('Siguiente'),false);
assert.equal(comic.navigateQuestions('Muéstrame una pregunta!'),true);assert.deepEqual(titles(),['A']);assert.equal(chip.textContent,'⚑ 2');
assert.equal(comic.navigateQuestions('Siguiente'),true);assert.deepEqual(titles(),['B']);assert.equal(chip.textContent,'⚑ 2');
assert.equal(comic.navigateQuestions('Anterior'),true);assert.deepEqual(titles(),['A']);
chip.click();assert.deepEqual(titles(),['B']);chip.click();assert.deepEqual(titles(),['A']);
a.resolved=true;comic.refreshAsks();assert.deepEqual(titles(),['B']);assert.equal(chip.textContent,'⚑ 1');
assert.equal(comic.navigateQuestions('Siguiente'),false);
console.log('rendered buttons, archive, chip, jump, retry, resolution and navigation passed');
