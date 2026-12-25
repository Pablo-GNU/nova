const {test} = require('node:test');
const assert = require('node:assert/strict');
const {createStyle} = require('../dist/shared-style.js');

function setup(initial = 'gentleman') {
  let cached = initial, shown = [], calls = [], error = '';
  const api = createStyle({read:()=>cached, write:value=>{cached=value;}, apply:value=>shown.push(value),
    invoke:async (name, args)=>{calls.push([name,args]); return api.reply(name,args);},
    error:value=>{error=value;}});
  return {api, shown, calls, cache:()=>cached, error:()=>error};
}

test('core wins on connection, remote events do not echo, and local success persists', async()=>{
  const x=setup(); x.api.reply=async (name,args)=>name==='style_get'?'pablo':args.avatar;
  await x.api.connected(); assert.equal(x.cache(),'linux-1');
  x.api.changed({avatar:'gentleman'}); assert.equal(x.cache(),'gentleman');
  assert.deepEqual(x.calls.map(c=>c[0]),['style_get']);
  await x.api.toggle(); assert.equal(x.cache(),'linux-1');
  assert.deepEqual(x.calls.at(-1),['style_set',{avatar:'pablo'}]);
});
test('refusal and offline roll back; unsupported old core retains local behavior',async()=>{
  const x=setup('linux-1'); x.api.reply=async name=>{if(name==='style_get') return 'pablo'; throw Error('refused');};
  await x.api.connected(); await x.api.toggle(); assert.equal(x.cache(),'linux-1'); assert.ok(x.error());
  x.api.offline(); await x.api.toggle(); assert.equal(x.cache(),'linux-1'); assert.ok(x.error());
  x.api.reply=async()=>{throw Error('unsupported');}; await x.api.connected(); await x.api.toggle(); assert.equal(x.cache(),'gentleman');
});
