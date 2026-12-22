const assert = require('node:assert/strict');
const email = require('../dist/email.js');
const fs = require('node:fs');
const html = fs.readFileSync(require('node:path').join(__dirname, '../dist/index.html'), 'utf8');
const formHtml = html.match(/<form id="email-form"[\s\S]*?<\/form>/)[0];
assert.doesNotMatch(formHtml, /<select\b/);
assert.match(formHtml, /class="comic-dropdown"/);
assert.match(formHtml, /id="email-preset"[^>]*class="comic-button"/);
assert.match(formHtml, /id="email-delete" type="checkbox"/);
assert.match(formHtml, /class="settings-persona"><input id="email-read"/);
const css = fs.readFileSync(require('node:path').join(__dirname, '../dist/schedules.css'), 'utf8');
assert.match(css, /\.email-form input:not\(\[type=checkbox\]\)\{[^}]*border:3px solid var\(--ink\);box-shadow:4px 4px 0 var\(--ink\)/);
class Element {
  constructor(tag='div') { this.tagName=tag; this.children=[]; this.handlers={}; this.value=''; this.checked=false; this.hidden=false; this.textContent=''; }
  addEventListener(name,fn) { this.handlers[name]=fn; }
  append(...nodes) { this.children.push(...nodes); }
  replaceChildren(...nodes) { this.children=nodes; }
  setAttribute(name,value) { this[name]=value; }
}
const ids=['items','status','form','name','address','preset','manual','imap-host','imap-port','smtp-host','smtp-port','username','password','read','send','reply','delete','save','cancel','gmail-help'];
const nodes=Object.fromEntries(ids.map(id=>['email-'+id,new Element()]));
const doc={getElementById:id=>nodes[id],createElement:tag=>new Element(tag)};
const field=id=>nodes['email-'+id];
const all=node=>[node,...node.children.flatMap(all)];
const button=label=>all(field('items')).find(node=>node.tagName==='button' && node.textContent===label);
const account={id:'a',name:'Principal',address:'a@gmail.com',imap_host:'imap.gmail.com',imap_port:993,imap_tls:'tls',smtp_host:'smtp.gmail.com',smtp_port:465,smtp_tls:'tls',username:'a@gmail.com',has_password:true,can_read:true,can_send:false,can_reply:true};
let calls=[],confirmation='',allow=false,testResult={ok:true,test:true};
const transport={list:async()=>({ok:true,accounts:[account]}),upsert:async value=>{calls.push({...value});return {ok:true,account};},delete:async id=>{calls.push(['delete',id]);return {ok:true};},test:async()=>testResult};
(async()=>{
 let changed; const view=await email.mount(doc,transport,async (_,fn)=>{changed=fn;},{dropdown:{create:node=>({get value(){return node.value;},set value(value){node.value=value;},appendChild(){},addEventListener(type,fn){node.addEventListener(type,fn);}})},confirm:message=>{confirmation=message;return allow;}});
 await view.open();
 const text=all(field('items')).map(n=>n.textContent).join(' ');
 for(const value of ['Principal','a@gmail.com','Leer','Responder']) assert.match(text,new RegExp(value));
 assert.ok(all(field('items')).some(node=>node.className==='conversation-caption' && node.textContent==='Solo Nova, desde el core, puede usar estas cuentas. Enviará, responderá o borrará solo cuando tú se lo pidas.'));
 button('Añadir cuenta').handlers.click();
 assert.equal(field('read').checked,true); assert.equal(field('send').checked,false); assert.equal(field('delete').checked,false);
 field('delete').checked=true;
 field('preset').value='other'; field('preset').handlers.change(); assert.equal(field('manual').hidden,false); assert.equal(field('gmail-help').hidden,true);
 field('preset').value='gmail'; field('preset').handlers.change();
 field('address').value='nuevo@gmail.com'; field('address').handlers.input();
 assert.equal(field('imap-host').value,'imap.gmail.com'); assert.equal(field('smtp-port').value,'465'); assert.equal(field('username').value,'nuevo@gmail.com');
 field('name').value='Nueva'; field('password').value='secret'; await field('form').handlers.submit({preventDefault(){}});
 assert.equal(field('password').value,''); assert.equal(calls[0].password,'secret'); assert.equal(calls[0].can_delete,true);
 changed({payload:[{...account,can_delete:true}]}); assert.ok(all(field('items')).some(node=>node.textContent==='Borrar' && node.className==='schedule-chip'));
 changed({payload:[account]}); button('Editar').handlers.click(); assert.equal(field('delete').checked,false); assert.equal(field('password').placeholder,'Guardada — déjala vacía para mantenerla');
 await field('form').handlers.submit({preventDefault(){}}); assert.equal('password' in calls[1],false);
 await button('Probar conexión').handlers.click(); assert.match(field('status').textContent,/Conexión correcta/);
 testResult={ok:false,error:{message:'Error de conexión'}}; await button('Probar conexión').handlers.click(); assert.equal(field('status').textContent,'Error de conexión');
 await button('Eliminar').handlers.click(); assert.equal(confirmation,'¿Eliminar la cuenta Principal? Nova dejará de poder usarla.'); assert.equal(calls.length,2);
 allow=true; await button('Eliminar').handlers.click(); assert.deepEqual(calls[2],['delete','a']);
 changed({payload:[account]}); assert.ok(button('Editar'));
 console.log('email list, form, password, test, delete and snapshots passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
