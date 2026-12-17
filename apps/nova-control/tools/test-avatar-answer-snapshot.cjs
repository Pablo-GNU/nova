const assert = require('node:assert/strict');
const {createController} = require('../dist/avatar.js');
(async () => {
  const calls=[];
  const c=createController({answer:async()=>calls.push('answer'),resolve:async()=>calls.push('resolve')});
  await c.answer({node:'n',session:'s',question_id:'q',attention_id:7,options:['yes'],answered:true,choice:'yes'},'yes');
  assert.deepEqual(calls,['resolve']);
  console.log('answered snapshot retries resolve without duplicate answer');
})().catch(error=>{console.error(error);process.exitCode=1;});
