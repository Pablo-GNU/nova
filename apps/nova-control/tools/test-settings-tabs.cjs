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
assert.match(html, /settings-tab-general[\s\S]*settings-tab-brain[\s\S]*settings-tab-voice[\s\S]*settings-tab-schedules[\s\S]*settings-tab-mail[\s\S]*settings-tab-mcp/);
assert.match(panel('general'), /settings-core-alternative/);
assert.match(panel('voice'), /settings-test-tone/);
assert.match(panel('voice'), /settings-test-microphone/);
assert.match(panel('schedules'), /schedules-dialog/);
assert.match(panel('mail'), /id="email-form"/);
assert.match(panel('mcp'), /id="mcp-form"/);
assert.match(html, /role="tablist"/);
for (const name of ['general','brain','voice','schedules','mail','mcp']) {
 assert.match(html, new RegExp(`id="settings-tab-${name}" role="tab" aria-controls="settings-panel-${name}"`));
 assert.match(html, new RegExp(`id="settings-panel-${name}" role="tabpanel" aria-labelledby="settings-tab-${name}"`));
}
assert.match(fs.readFileSync(path.join(dist,'app.css'),'utf8'), /\.settings-tabs\{[^}]*overflow-x:auto/);
class Element {
  constructor() { this.handlers={}; this.hidden=false; this.dataset={}; this.children=[]; this.disabled=false; }
  addEventListener(name, fn) { this.handlers[name]=fn; }
  setAttribute(name, value) { this[name]=value; }
  insertAdjacentElement() {}
  replaceChildren() { this.children=[]; }
  appendChild(node) { this.children.push(node); }
  focus() { document.activeElement=this; }
}
const names=['general','brain','voice','schedules','mail','mcp'];
const ids=['open','dialog','close','widget','voice','autostart','status','core-alternative','core-alternative-save','input','output','refresh-devices','test-tone','tone-diagnostic','test-microphone','microphone-diagnostic','brain-model','brain-level','brain-apply','brain-status','persona-gentleman','persona-neutral','persona-error',...names.flatMap(n=>[`tab-${n}`,`panel-${n}`])];
const nodes=Object.fromEntries(ids.map(id=>[`settings-${id}`,new Element()]));
nodes['settings-dialog'].hidden=true;
const document={getElementById:id=>nodes[id],createElement:()=>new Element(),addEventListener(){},activeElement:nodes['settings-open']};
let saved=null, opens=0, mcpOpens=0;
const window={localStorage:{getItem:()=>saved,setItem:(_,v)=>{saved=v;}},ComicDropdown:{create(node){node.trigger=node;node.close=()=>{};return node;}},schedulesView:Promise.resolve({open:()=>{opens++;}}),mcpView:Promise.resolve({open:()=>{mcpOpens++;}})};
vm.runInNewContext(fs.readFileSync(path.join(dist,'settings.js'),'utf8'),{window,document,String});
(async()=>{
 const settings=window.Settings.create({invoke:async name=> name==='settings_get'?{widget:false,autostart:{state:'disabled'}}:name==='persona_get'?'gentleman':name==='voice_devices'?{inputs:[],outputs:[],missing_notice:''}:null});
 assert.equal(nodes['settings-panel-general'].hidden,false);
 nodes['settings-tab-general'].handlers.keydown({key:'ArrowRight',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-brain']); assert.equal(nodes['settings-panel-brain'].hidden,false);
 nodes['settings-tab-voice'].handlers.click();
 assert.equal(nodes['settings-panel-general'].hidden,true); assert.equal(nodes['settings-panel-voice'].hidden,false); assert.equal(saved,'voice');
 nodes['settings-tab-voice'].handlers.keydown({key:'ArrowRight',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-schedules']); assert.equal(nodes['settings-tab-schedules']['aria-selected'],'true');
 await Promise.resolve(); assert.equal(opens,1);
 await settings.openTab('mail'); assert.equal(nodes['settings-panel-mail'].hidden,false); assert.equal(saved,'mail');
 nodes['settings-tab-mail'].handlers.keydown({key:'ArrowRight',preventDefault(){}});
 assert.equal(document.activeElement,nodes['settings-tab-mcp']); assert.equal(nodes['settings-panel-mcp'].hidden,false); assert.equal(saved,'mcp');
 await Promise.resolve(); assert.equal(mcpOpens,1);
 window.Settings.create({invoke:async()=>null});
 assert.equal(nodes['settings-panel-mcp'].hidden,false, 'last tab is restored');
 console.log('settings tabs, keyboard, storage and schedule navigation passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
