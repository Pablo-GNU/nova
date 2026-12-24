const assert=require('node:assert/strict');
const secrets=require('../dist/secrets.js');
class Element {
 constructor(tag='div'){this.tagName=tag;this.children=[];this.handlers={};this.value='';this.textContent='';this.hidden=false;}
 addEventListener(name,fn){this.handlers[name]=fn;} append(...nodes){this.children.push(...nodes);} replaceChildren(...nodes){this.children=nodes;}
}
const ids=['items','status','form','name','value','destinations','save','cancel','value-hint'];
const nodes=Object.fromEntries(ids.map(id=>['secret-'+id,new Element()]));
const doc={getElementById:id=>nodes[id],createElement:tag=>new Element(tag)};
const field=id=>nodes['secret-'+id], all=node=>[node,...node.children.flatMap(all)], button=(node,label)=>all(node).find(n=>n.tagName==='button'&&n.textContent===label);
const entry={name:'TOKEN',destinations:['http://localhost:8123'],used_by:['Servidor'],last_used_at:null};
let calls=[], result={ok:true,secret:entry}, allow=false, confirmation='';
const transport={list:async()=>({ok:true,secrets:[entry]}),upsert:args=>{calls.push({...args});return Promise.resolve(result);},delete:async name=>{calls.push(name);return {ok:false,error:{message:'En uso por Servidor'}};}};
(async()=>{
 let invokes=[];const client=secrets.client((...args)=>invokes.push(args));client.list();client.upsert({create:true,name:'X',value:'x',destinations:[]});client.delete('X');assert.deepEqual(invokes,[['secret_list'],['secret_upsert',{create:true,name:'X',value:'x',destinations:[]}],['secret_delete',{name:'X'}]]);
 let changed;const view=await secrets.mount(doc,transport,async (_,fn)=>{changed=fn;},{confirm:msg=>{confirmation=msg;return allow;}});await view.open();
 let text=all(field('items')).map(n=>n.textContent).join(' ');for(const s of ['TOKEN','http://localhost:8123','Servidor','Nunca usado'])assert.ok(text.includes(s));
 await button(field('items'),'Eliminar').handlers.click();assert.ok(confirmation.includes('TOKEN'));assert.equal(calls.length,0);allow=true;await button(field('items'),'Eliminar').handlers.click();assert.equal(field('status').textContent,'En uso por Servidor');
 button(field('items'),'Editar').handlers.click();assert.equal(field('name').readOnly,true);assert.equal(field('value').value,'');assert.ok(field('value-hint').textContent.includes('vacío'));
 field('value').value='temporary';changed({payload:{supported:true,secrets:[entry]}});assert.equal(field('value').value,'temporary');field('cancel').handlers.click();assert.equal(field('value').value,'');
 button(field('items'),'Añadir secreto').handlers.click();field('name').value='token';field('name').handlers.input();assert.equal(field('name').value,'TOKEN');field('value').value='temporary';field('destinations').value='http://localhost:8123';const pending=field('form').handlers.submit({preventDefault(){}});assert.equal(field('value').value,'');await pending;assert.equal(calls.at(-1).value,'temporary');assert.ok(field('status').textContent.includes('${secret:TOKEN}'));
 button(field('items'),'Editar').handlers.click();field('value').value='other';result={ok:false,error:{message:'No guardado'}};await field('form').handlers.submit({preventDefault(){}});assert.equal(field('value').value,'');assert.ok(field('status').textContent.includes('No guardado'));assert.ok(field('status').textContent.includes('de nuevo'));
 field('value').value='clear me';view.close();assert.equal(field('value').value,'');
 button(field('items'),'Editar').handlers.click();field('destinations').value='http://localhost:8123';result={ok:true,secret:entry};await field('form').handlers.submit({preventDefault(){}});assert.equal(calls.at(-1).value,null);assert.equal(calls.at(-1).create,false);
 button(field('items'),'Añadir secreto').handlers.click();const before=calls.length;field('name').value='1BAD';field('value').value='invalid-value';await field('form').handlers.submit({preventDefault(){}});assert.equal(calls.length,before);field('name').value='VALID';field('destinations').value=Array(17).fill('https://example.test').join('\n');await field('form').handlers.submit({preventDefault(){}});assert.equal(calls.length,before);field('cancel').handlers.click();assert.equal(field('value').value,'');
 for(const value of ['temporary','other','clear me','invalid-value']) assert.ok(!JSON.stringify(nodes).includes(value));
 changed({payload:{supported:true,secrets:[{...entry,name:'<img onerror=alert(1)>'}]}});assert.ok(all(field('items')).some(n=>n.textContent==='<img onerror=alert(1)>'));
 changed({payload:{supported:false,secrets:[]}});assert.equal(field('form').hidden,true);assert.ok(field('status').textContent.includes('Actualiza core para usar los secretos'));
 console.log('Secrets view passed');
})().catch(error=>{console.error(error);process.exitCode=1;});

// Independent scenarios continue after failures so every requested regression has a RED result.
(async()=>{
 const cases=[];
 const test=(name,fn)=>cases.push([name,fn]);
 const make=async()=>{
  const n=Object.fromEntries(ids.map(id=>['secret-'+id,new Element()]));
  const d={getElementById:id=>n[id],createElement:tag=>new Element(tag)}, f=id=>n['secret-'+id];
  let push;const t={list:async()=>({ok:true,secrets:[entry]}),upsert:async()=>({ok:true,secret:entry}),delete:async()=>({ok:true})};
  const view=await secrets.mount(d,t,async(_,fn)=>{push=fn;},{confirm:()=>true});await view.open();
  const edit=()=>button(f('items'),'Editar').handlers.click();
  const submit=()=>f('form').handlers.submit({preventDefault(){}});
  return {n,f,t,view,edit,submit,push:event=>push({payload:event})};
 };
 test('save core error',async()=>{const x=await make();x.edit();x.f('value').value='secret-one';x.t.upsert=async()=>({ok:false,error:{message:'Ya existe un secreto con ese nombre'}});await x.submit();assert.equal(x.f('status').textContent,'Ya existe un secreto con ese nombre. Escribe el valor de nuevo.');});
 test('save rejection and redaction',async()=>{const x=await make();x.edit();x.f('value').value='secret-two';x.t.upsert=async()=>{throw 'Fallo de conexión';};await x.submit();assert.equal(x.f('status').textContent,'Fallo de conexión. Escribe el valor de nuevo.');assert.ok(!JSON.stringify(x.n).includes('secret-two'));assert.ok(!JSON.stringify(x.view).includes('secret-two'));x.f('value').value='secret-three';x.t.upsert=async()=>{throw 'Error secret-three';};await x.submit();assert.equal(x.f('status').textContent,'No se pudo guardar. Escribe el valor de nuevo.');assert.ok(!JSON.stringify(x.n).includes('secret-three'));});
 test('punctuated errors stay unchanged',async()=>{for(const punctuation of ['.','!','?']){const x=await make();x.edit();x.f('value').value='secret';x.t.upsert=async()=>({ok:false,error:{message:'Error'+punctuation}});await x.submit();assert.equal(x.f('status').textContent,'Error'+punctuation+' Escribe el valor de nuevo.');}});
 test('edit without value error',async()=>{const x=await make();x.edit();x.t.upsert=async()=>({ok:false,error:{message:'No autorizado'}});await x.submit();assert.equal(x.f('status').textContent,'No autorizado');});
 test('core error cannot echo value',async()=>{const x=await make();x.edit();x.f('value').value='secret-core';x.t.upsert=async()=>({ok:false,error:{message:'Rechazado secret-core'}});await x.submit();assert.equal(x.f('status').textContent,'No se pudo guardar. Escribe el valor de nuevo.');assert.ok(!JSON.stringify(x.n).includes('secret-core'));});
 for(const exit of ['cancel','close','open another']) for(const success of [true,false]) test(`late ${exit} ${success}`,async()=>{const x=await make();const add=button(x.f('items'),'Añadir secreto');x.edit();x.f('value').value='old-value';let resolve;x.t.upsert=()=>new Promise(r=>{resolve=r;});const pending=x.submit();if(exit==='cancel')x.f('cancel').handlers.click();else if(exit==='close')x.view.close();(exit==='open another' ? add : button(x.f('items'),'Añadir secreto')).handlers.click();x.f('name').value='NEW';x.f('value').value='new-value';x.f('status').textContent='current';assert.equal(x.f('save').disabled,false);resolve(success?{ok:true,secret:entry}:{ok:false,error:{message:'old error'}});await pending;assert.equal(x.f('form').hidden,false);assert.equal(x.f('name').value,'NEW');assert.equal(x.f('value').value,'new-value');assert.equal(x.f('status').textContent,'current');assert.equal(x.f('save').disabled,false);});
 test('sorted local update',async()=>{const x=await make();x.push({supported:true,secrets:[{...entry,name:'ZED'}]});button(x.f('items'),'Añadir secreto').handlers.click();x.f('name').value='ALPHA';x.f('value').value='value';x.t.upsert=async()=>({ok:true,secret:{...entry,name:'ALPHA'}});await x.submit();assert.deepEqual(x.f('items').children.filter(n=>n.tagName==='section').map(n=>n.children[0].textContent),['ALPHA','ZED']);});
 test('supported after unsupported',async()=>{const x=await make();x.push({supported:false,secrets:[]});x.push({supported:true,secrets:[entry]});assert.equal(x.f('status').textContent,'');});
 test('list and delete rejection',async()=>{const x=await make();x.t.list=async()=>{throw 'Lista rechazada';};await x.view.open();assert.equal(x.f('status').textContent,'Lista rechazada');x.t.delete=async()=>{throw 'Borrado rechazado';};await button(x.f('items'),'Eliminar').handlers.click();assert.equal(x.f('status').textContent,'Borrado rechazado');});
 test('mount failure warning',async()=>{const fs=require('node:fs'),vm=require('node:vm');let warning;const window={__TAURI__:{core:{invoke(){}},event:{listen:async()=>{throw 'private request data';}}}};vm.runInNewContext(fs.readFileSync(require.resolve('../dist/secrets.js'),'utf8'),{window,document:{getElementById(){return new Element();}},console:{warn(...args){warning=args;}}});await window.secretsView.catch(()=>{});await Promise.resolve();assert.ok(warning);assert.ok(!JSON.stringify(warning).includes('private request data'));});
 test('iPhone selectable status',async()=>{const fs=require('node:fs'),path=require('node:path');const css=fs.readFileSync(path.join(__dirname,'../dist/schedules.css'),'utf8');assert.match(css,/#secret-status\s*\{[^}]*-webkit-user-select\s*:\s*text/);});
 for(const [name,fn] of cases) try {await fn();console.log('PASS',name);} catch(e){console.error('FAIL',name,e.message);process.exitCode=1;}
})();
