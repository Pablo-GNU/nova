const assert = require('node:assert/strict');
const { createTransport } = require('../dist/avatar-native.js');
(async () => {
  const calls = [];
  let drags = 0;
  const transport = createTransport(async (name, args) => { calls.push([name, args]); return 'ok'; }, () => { drags++; return Promise.resolve('dragged'); });
  assert.equal(await transport.startDragging(), 'dragged');
  assert.equal(drags, 1);
  const ask = {node:'n', session:'s', question_id:'q', attention_id:7, options:['sí']};
  assert.equal(await transport.send('hola'), 'ok');
  await transport.answer(ask, 'sí');
  await transport.answer(ask, {value:'texto', values:['sí','no'], following:[{value:'otra', values:null}]});
  await transport.resolve(ask);
  await transport.resize(340,384);
  await transport.openMain();
  assert.deepEqual(calls, [
    ['chat_send', {text:'hola'}],
    ['answer_ask', {node:'n', session:'s', questionId:'q', attentionId:7, value:'sí'}],
    ['answer_ask', {node:'n', session:'s', questionId:'q', attentionId:7, value:'texto', values:['sí','no'], following:[{value:'otra', values:null}]}],
    ['resolve_ask', {attentionId:7}],
    ['avatar_resize', {width:340,height:384}],
    ['avatar_open_main', undefined]
  ]);
  console.log('avatar native transport passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
