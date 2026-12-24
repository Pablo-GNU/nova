const assert = require('node:assert/strict');
const mcp = require('../dist/mcp.js');
class Element {
  constructor(tag='div') { this.tagName=tag; this.children=[]; this.handlers={}; this.value=''; this.checked=false; this.hidden=false; this.textContent=''; }
  addEventListener(name,fn) { this.handlers[name]=fn; }
  append(...nodes) { this.children.push(...nodes); }
  appendChild(node) { this.children.push(node); }
  replaceChildren(...nodes) { this.children=nodes; }
  setAttribute(name,value) { this[name]=value; }
  removeAttribute(name) { delete this[name]; }
  cloneNode() { return new Element(this.tagName); }
}
const ids=['items','status','form','name','kind','description','enabled','local','remote','command','args','env','headers','network','network-label','binds','url','save','cancel','add-env','add-headers','add-bind','input-template','secret-template'];
const nodes=Object.fromEntries(ids.map(id=>['mcp-'+id,new Element()]));
const doc={getElementById:id=>nodes[id],createElement:tag=>new Element(tag)};
const field=id=>nodes['mcp-'+id];
const all=node=>[node,...node.children.flatMap(all)];
const button=(node,label)=>all(node).find(n=>n.tagName==='button' && n.textContent===label);
const server={id:'a',name:'Herramientas',kind:'local',description:'Descripción',enabled:true,command:'npx',args:['uno'],env:[{name:'TOKEN',has_value:true}],headers:[],network:true,binds:[]};
let calls=[],confirmation='',allow=false,testResult={ok:true,tools:[{name:'buscar'},{name:'leer'}]},upsertResult={ok:true,server};
const transport={list:async()=>({ok:true,servers:[server]}),upsert:async value=>{calls.push(JSON.parse(JSON.stringify(value)));return upsertResult;},delete:async id=>{calls.push(['delete',id]);return {ok:true};},test:async()=>testResult};
const dropdown={create:node=>({get value(){return node.value;},set value(value){node.value=value;},appendChild(){},addEventListener(type,fn){node.addEventListener(type,fn);}})};
(async()=>{
 const invocations=[]; const client=mcp.client((...args)=>{invocations.push(args);}); client.list(); client.upsert({name:'x'}); client.delete('a'); client.test('a'); assert.deepEqual(invocations,[['mcp_list'],['mcp_upsert',{server:{name:'x'}}],['mcp_delete',{id:'a'}],['mcp_test',{id:'a'}]]);
 let changed; const view=await mcp.mount(doc,transport,async (_,fn)=>{changed=fn;},{dropdown,confirm:message=>{confirmation=message;return allow;}});
 await view.open();
 const text=all(field('items')).map(n=>n.textContent).join(' ');
 for(const value of ['Herramientas','Local','Activo','Descripción']) assert.ok(text.includes(value));
 await button(field('items'),'Probar').handlers.click(); assert.ok(field('status').textContent.includes('Conectado: 2 herramientas')); assert.ok(field('status').textContent.includes('buscar')); assert.ok(field('status').textContent.includes('leer'));
 testResult={ok:false,error:{message:'Error real'}}; await button(field('items'),'Probar').handlers.click(); assert.equal(field('status').textContent,'Error real');
 await button(field('items'),'Eliminar').handlers.click(); assert.equal(confirmation,'¿Eliminar el servidor Herramientas? Nova dejará de poder usarlo.'); assert.equal(calls.length,0);
 allow=true; await button(field('items'),'Eliminar').handlers.click(); assert.deepEqual(calls[0],['delete','a']);
 changed({payload:[{...server,kind:'remote',enabled:false}]}); assert.ok(all(field('items')).some(n=>n.textContent==='Remoto')); assert.ok(all(field('items')).some(n=>n.textContent==='Desactivado'));
 changed({payload:[server]}); button(field('items'),'Editar').handlers.click();
 assert.equal(field('local').hidden,false); assert.equal(field('remote').hidden,true);
 let row=field('env').children[0]; assert.equal(row.children[1].placeholder,'Guardado — déjalo vacío para mantenerlo');
 field('args').value='uno\ndos\n'; field('network').checked=false; field('network').handlers.change(); assert.equal(field('network-label').textContent,'Sin red');
 field('add-bind').handlers.click(); row=field('binds').children[0]; row.children[0].value='/datos'; row.children[1].children[0].value='write';
 await field('form').handlers.submit({preventDefault(){}}); assert.deepEqual(calls[1].args,['uno','dos']); assert.equal(calls[1].network,false); assert.deepEqual(calls[1].binds,[{path:'/datos',writable:true}]); assert.deepEqual(calls[1].env,{});
 button(field('items'),'Editar').handlers.click(); row=field('env').children[0]; button(row,'Quitar').handlers.click(); await field('form').handlers.submit({preventDefault(){}}); assert.equal(calls[2].env.TOKEN,'');
 button(field('items'),'Añadir servidor').handlers.click(); assert.equal(field('network').checked,true); field('kind').value='remote'; field('kind').handlers.change(); assert.equal(field('local').hidden,true); assert.equal(field('remote').hidden,false);
 field('name').value='remoto'; field('url').value='https://example.test'; field('add-headers').handlers.click(); row=field('headers').children[0]; row.children[0].value='Authorization'; row.children[1].value='secret';
 await field('form').handlers.submit({preventDefault(){}}); assert.equal(calls[3].headers.Authorization,'secret'); assert.equal(row.children[1].value,''); assert.equal(calls[3].command,null); assert.equal(calls[3].url,'https://example.test');
 const remote={...server,kind:'remote',command:null,url:'https://example.test',env:[],headers:[{name:'Authorization',has_value:true}]}; changed({payload:[remote]}); button(field('items'),'Editar').handlers.click(); row=field('headers').children[0]; assert.equal(row.children[1].placeholder,'Guardado — déjalo vacío para mantenerlo'); await field('form').handlers.submit({preventDefault(){}}); assert.deepEqual(calls[4].headers,{});
 changed({payload:[remote]}); button(field('items'),'Editar').handlers.click(); row=field('headers').children[0]; button(row,'Quitar').handlers.click(); await field('form').handlers.submit({preventDefault(){}}); assert.equal(calls[5].headers.Authorization,'');
 changed({payload:[server]}); button(field('items'),'Editar').handlers.click(); row=field('env').children[0]; row.children[1].value='another secret'; upsertResult={ok:false,error:{message:'No guardado'}}; await field('form').handlers.submit({preventDefault(){}}); assert.equal(row.children[1].value,''); assert.equal(field('status').textContent,'No guardado'); assert.equal(field('form').hidden,false); field('cancel').handlers.click(); assert.equal(field('form').hidden,true);
 changed({payload:[{...server,env:[{name:'TOKEN',has_value:true,refs:['<img src=x>', 'API_KEY']}]}]}); button(field('items'),'Editar').handlers.click(); row=field('env').children[0]; assert.ok(row.children.some(n=>n.textContent==='Secretos: <img src=x>, API_KEY')); assert.equal(row.children.length,4); field('cancel').handlers.click();
 changed({payload:[remote]}); button(field('items'),'Editar').handlers.click(); row=field('headers').children[0]; assert.equal(row.children.length,3); field('cancel').handlers.click();
 changed({payload:[{...remote,headers:[{name:'Authorization',has_value:true,refs:['TOKEN']}]}]}); button(field('items'),'Editar').handlers.click(); row=field('headers').children[0]; assert.ok(row.children.some(n=>n.textContent==='Secretos: TOKEN')); field('cancel').handlers.click();
 console.log('MCP list, forms, secrets, binds, network, test, delete and snapshots passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
