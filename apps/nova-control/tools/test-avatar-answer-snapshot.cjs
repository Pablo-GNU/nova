const assert = require('node:assert/strict');
const {createController} = require('../dist/avatar.js');
(async () => {
  const calls=[];
  const c=createController({answer:async()=>calls.push('answer'),resolve:async()=>calls.push('resolve')});
  await c.answer({node:'n',session:'s',question_id:'q',attention_id:7,options:['yes'],answered:true,choice:'yes'},'yes');
  assert.deepEqual(calls,['resolve']);
  console.log('answered snapshot retries resolve without duplicate answer');
})().catch(error=>{console.error(error);process.exitCode=1;});
(async () => {
  const calls = [];
  const ask = { node: 'n', session: 's', question_id: 'q', attention_id: 7, options: ['yes', 'no'], answered: true, choice: 'yes' };
  const controller = createController({ answer: async () => calls.push('answer'), resolve: async () => { if (calls.push('resolve') === 1) throw Error('offline'); } });
  await assert.rejects(controller.answer(ask, 'no'), /respuesta/i);
  assert.deepEqual(calls, []);
  await assert.rejects(controller.answer(ask, 'yes'), /offline/);
  await Promise.all([controller.answer(ask, 'yes'), controller.answer(ask, 'yes')]);
  await controller.answer(ask, 'yes');
  assert.deepEqual(calls, ['resolve', 'resolve']);
})().catch(error => { console.error(error); process.exitCode = 1; });
