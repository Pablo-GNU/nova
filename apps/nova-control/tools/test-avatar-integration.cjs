const assert = require('node:assert/strict');
const { connect } = require('../dist/avatar-native.js');
(async () => {
  const handlers = {}, events = [];
  const ask = {node:'n',session:'s',question_id:'q',attention_id:7,options:['yes']};
  const view = {dispatch: e => events.push(e)};
  await connect(view, async (name, fn) => { handlers[name]=fn; }, async name => {
    assert.equal(name, 'bridge_snapshot');
    handlers['nova-push']({payload:{version:2,kind:'delta',chat_id:'new',text:'new'}});
    return {transcript_version:1,messages:[{role:'assistant',origin:'push',chat_id:'old',text:'question',asks:[ask]}]};
  });
  assert.deepEqual(events.map(e=>[e.type,e.payload.kind,e.payload.text]), [['nova-push','final','question'],['nova-push','delta','new']]);
  handlers['attention-changed']({payload:{item:{id:7,resolved_at:1}}});
  assert.equal(events.at(-1).type,'attention-changed');
  handlers['chat-event']({payload:{kind:'final',text:'reply'}});
  assert.equal(events.at(-1).payload.text,'reply');
  console.log('avatar snapshot and event integration passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
