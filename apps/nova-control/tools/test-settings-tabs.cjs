const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const vm = require('node:vm');
const dist = path.join(__dirname, '../dist');
const html = fs.readFileSync(path.join(dist, 'index.html'), 'utf8');
const panel = name => html.split(`id="settings-panel-${name}"`)[1].split('</section>')[0];
assert.doesNotMatch(html, /id="schedules-open"/);
assert.doesNotMatch(panel('general'), /settings-persona|settings-brain-model/);
assert.match(panel('brain'), /settings-persona/);
assert.match(panel('brain'), /settings-brain-model/);
assert.match(html, /settings-tab-general[\s\S]*settings-tab-brain[\s\S]*settings-tab-voice[\s\S]*settings-tab-skills[\s\S]*settings-tab-schedules[\s\S]*settings-tab-quiet[\s\S]*settings-tab-mail[\s\S]*settings-tab-mcp[\s\S]*settings-tab-secrets/);
assert.match(panel('general'), /settings-core-alternative/);
assert.match(panel('voice'), /settings-test-tone/);
assert.match(panel('voice'), /settings-test-microphone/);
assert.match(panel('schedules'), /schedules-dialog/);
assert.match(panel('mail'), /id="email-form"/);
assert.match(panel('mcp'), /id="mcp-form"/);
assert.match(panel('secrets'), /id="secret-form"/);
assert.match(html, /role="tablist"/);
for (const name of ['general','brain','voice','skills','schedules','quiet','mail','mcp','secrets']) {
 assert.match(html, new RegExp(`id="settings-tab-${name}" role="tab" aria-controls="settings-panel-${name}"`));
 assert.match(html, new RegExp(`id="settings-panel-${name}" role="tabpanel" aria-labelledby="settings-tab-${name}"`));
}
const css = fs.readFileSync(path.join(dist,'app.css'),'utf8');
assert.doesNotMatch(css, /\.settings-tabs\{[^}]*overflow-x\s*:\s*auto/);
assert.match(html, /role="tablist" aria-orientation="vertical"/);
assert.match(html, /id="settings-sections-toggle"[^>]*aria-expanded="false"/);
for (const name of namesForIcons()) assert.match(html, new RegExp(`id="settings-tab-${name}"[^>]*><svg[^>]*aria-hidden="true"`));
function namesForIcons() { return ['general','brain','voice','skills','schedules','quiet','mail','mcp','secrets']; }
assert.match(css, /\.comic-panel\{(?=[^}]*display\s*:\s*flex)(?=[^}]*flex-direction\s*:\s*column)[^}]*\}/);
assert.match(css, /\.platform-mobile\s+\.mobile-sheet>div\{[^}]*overflow:auto/);
class Element {
  constructor(tag='div') { this.tagName=tag; this.handlers={}; this.hidden=false; this.dataset={}; this.children=[]; this.disabled=false; this.value=''; this.textContent=''; }
  addEventListener(name, fn) { this.handlers[name]=fn; }
  setAttribute(name, value) { this[name]=value; }
  insertAdjacentElement() {}
  replaceChildren(...nodes) { this.children=nodes; }
  append(...nodes) { this.children.push(...nodes); }
  appendChild(node) { this.children.push(node); }
  focus() { document.activeElement=this; }
  getAttribute(name) { return this[name]; }
  contains(node) { return node === this || this.children.includes(node); }
  querySelector() { return this.label; }
}
const names=['general','brain','voice','skills','schedules','quiet','mail','mcp','secrets'];
const ids=['open','dialog','close','widget','voice','autostart','status','core-alternative','core-alternative-save','input','output','refresh-devices','test-tone','tone-diagnostic','test-microphone','microphone-diagnostic','brain-model','brain-level','brain-apply','brain-status','persona-gentleman','persona-neutral','persona-error',...names.flatMap(n=>[`tab-${n}`,`panel-${n}`])];
const nodes=Object.fromEntries(ids.map(id=>[`settings-${id}`,new Element()]));
nodes['settings-dialog'].hidden=true;
const toggle=nodes['settings-sections-toggle']=new Element('button'), sections=nodes['settings-sections']=new Element();
toggle.label=new Element('span'); toggle['aria-expanded']='false';
const classes=new Set(); sections.classList={add:n=>classes.add(n),remove:n=>classes.delete(n),toggle(n,on){on?classes.add(n):classes.delete(n);}};
for (const id of ['items','status','form','name','value','destinations','save','cancel','value-hint']) nodes['secret-'+id]=new Element();
const documentHandlers={};
const document={getElementById:id=>nodes[id],createElement:tag=>new Element(tag),addEventListener(name,fn){documentHandlers[name]=fn;},activeElement:nodes['settings-open']};
let saved=null, opens=0, mcpOpens=0, quietOpens=0;
const window={localStorage:{getItem:()=>saved,setItem:(_,v)=>{saved=v;}},ComicDropdown:{create(node){node.trigger=node;node.close=()=>{};return node;}},schedulesView:Promise.resolve({open:()=>{opens++;}}),quietView:Promise.resolve({open:()=>{quietOpens++;}}),mcpView:Promise.resolve({open:()=>{mcpOpens++;}})};
vm.runInNewContext(fs.readFileSync(path.join(dist,'settings.js'),'utf8'),{window,document,String});
(async()=>{
 const settings=window.Settings.create({invoke:async name=> name==='settings_get'?{widget:false,autostart:{state:'disabled'}}:name==='persona_get'?'gentleman':name==='voice_devices'?{inputs:[],outputs:[],missing_notice:''}:null});
 assert.equal(nodes['settings-panel-general'].hidden,false);
 toggle.handlers.click(); assert.equal(toggle['aria-expanded'],'true'); assert(classes.has('open'));
 nodes['settings-tab-general'].handlers.keydown({key:'ArrowDown',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-brain']);
 nodes['settings-tab-brain'].handlers.keydown({key:'ArrowUp',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-general']);
 nodes['settings-tab-brain'].handlers.click(); assert.equal(toggle['aria-expanded'],'false'); assert.equal(document.activeElement,toggle); assert.equal(toggle.label.textContent,'Secciones · Cerebro');
 nodes['settings-dialog'].hidden=false; toggle.handlers.click(); documentHandlers.keydown({key:'Escape',preventDefault(){}}); assert.equal(toggle['aria-expanded'],'false'); assert.equal(document.activeElement,toggle); assert.equal(nodes['settings-dialog'].hidden,false); nodes['settings-dialog'].hidden=true;
 toggle.handlers.click(); documentHandlers.pointerdown({target:new Element()}); assert.equal(toggle['aria-expanded'],'false'); assert.equal(document.activeElement,toggle);
 nodes['settings-tab-general'].handlers.keydown({key:'ArrowRight',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-brain']); assert.equal(nodes['settings-panel-brain'].hidden,false);
 nodes['settings-tab-voice'].handlers.click();
 assert.equal(nodes['settings-panel-general'].hidden,true); assert.equal(nodes['settings-panel-voice'].hidden,false); assert.equal(saved,'voice');
 nodes['settings-tab-voice'].handlers.keydown({key:'ArrowRight',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-skills']); assert.equal(nodes['settings-tab-skills']['aria-selected'],'true');
 nodes['settings-tab-skills'].handlers.keydown({key:'ArrowRight',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-schedules']); assert.equal(nodes['settings-tab-schedules']['aria-selected'],'true');
 await Promise.resolve(); assert.equal(opens,1);
 nodes['settings-tab-schedules'].handlers.keydown({key:'ArrowRight',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-quiet']);
 await Promise.resolve(); assert.equal(quietOpens,1);
 await settings.openTab('mail'); assert.equal(nodes['settings-panel-mail'].hidden,false); assert.equal(saved,'mail');
 nodes['settings-tab-mail'].handlers.keydown({key:'ArrowRight',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-mcp']); assert.equal(nodes['settings-panel-mcp'].hidden,false); assert.equal(saved,'mcp');
 await Promise.resolve(); assert.equal(mcpOpens,1);
 window.Settings.create({invoke:async()=>null});
 assert.equal(nodes['settings-panel-mcp'].hidden,false, 'last tab is restored');
 let scrolled=[]; for (const name of names) nodes[`settings-tab-${name}`].scrollIntoView=options=>scrolled.push([name,options.block,options.inline]);
 nodes['settings-tab-mcp'].handlers.click(); assert.deepEqual(scrolled.pop(),['mcp','nearest','nearest']);
 nodes['settings-tab-mcp'].handlers.keydown({key:'ArrowRight',preventDefault(){}}); assert.deepEqual(scrolled.pop(),['secrets','nearest','nearest']);
 delete nodes['settings-tab-mcp'].scrollIntoView; nodes['settings-tab-mcp'].handlers.click();
 const secrets=require('../dist/secrets.js'); const view=await secrets.mount(document,{list:async()=>({ok:true,secrets:[]})},async()=>{}, {confirm:()=>true}); window.secretsView=Promise.resolve(view);
 nodes['settings-tab-secrets'].handlers.click(); await Promise.resolve(); await Promise.resolve();
 let add=nodes['secret-items'].children.find(n=>n.textContent==='Añadir secreto'); add.handlers.click(); nodes['secret-value'].value='tab-secret';
 nodes['settings-tab-mcp'].handlers.click(); assert.equal(nodes['secret-value'].value,''); await Promise.resolve(); assert.equal(nodes['secret-form'].hidden,true);
 nodes['settings-tab-secrets'].handlers.click(); await Promise.resolve(); await Promise.resolve(); add=nodes['secret-items'].children.find(n=>n.textContent==='Añadir secreto'); add.handlers.click(); nodes['secret-value'].value='close-secret';
 nodes['settings-close'].handlers.click(); assert.equal(nodes['secret-value'].value,''); await Promise.resolve(); assert.equal(nodes['secret-form'].hidden,true);
 console.log('settings tabs, keyboard, storage and schedule navigation passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
