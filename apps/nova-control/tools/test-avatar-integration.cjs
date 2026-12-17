const assert = require('node:assert/strict');
const { connect } = require('../dist/avatar-native.js');
(async () => {
  const handlers = {}, events = [];
  const ask = {node:'n',session:'s',question_id:'q',attention_id:7,options:['yes']};
  const view = {dispatch: e => events.push(e)};
  await connect(view, async (name, fn) => { handlers[name]=fn; }, async name => {
    assert.equal(name, 'bridge_snapshot');
    handlers['chat-event']({payload:{version:1,kind:'delta',text:'old-chat'}});
    handlers['nova-push']({payload:{version:0,kind:'delta',text:'old-push'}});
    handlers['chat-event']({payload:{kind:'delta',text:'unversioned'}});
    handlers['pairing']({payload:{active:false}});
    handlers['conn-state']({payload:{state:'new'}});
    handlers['nova-push']({payload:{version:2,kind:'delta',chat_id:'new',text:'new'}});
    return {transcript_version:1,pairing:{active:true},'conn-state':{state:'old'},messages:[{role:'assistant',origin:'push',chat_id:'old',text:'question',asks:[ask]}]};
  });
  assert.deepEqual(events.map(e=>[e.type,e.payload.kind,e.payload.text]), [['nova-push','final','question'],['chat-event','delta','unversioned'],['pairing',undefined,undefined],['conn-state',undefined,undefined],['nova-push','delta','new']]);
  assert.equal(events.find(e=>e.type==='pairing').payload.active,false);
  assert.equal(events.find(e=>e.type==='conn-state').payload.state,'new');
  handlers['attention-changed']({payload:{item:{id:7,resolved_at:1}}});
  assert.equal(events.at(-1).type,'attention-changed');
  handlers['chat-event']({payload:{kind:'final',text:'reply'}});
  assert.equal(events.at(-1).payload.text,'reply');
  console.log('avatar snapshot and event integration passed');
})().catch(error=>{console.error(error);process.exitCode=1;});
(async () => {
  const handlers={}, events=[], errors=[], delays=[]; let snapshots=0, registrations=0;
  const view={dispatch:e=>events.push(e)};
  await connect(view, async (type, cb) => {
    registrations++;
    if (type==='nova-push' && registrations===2) { handlers['chat-event']({payload:{kind:'delta',text:'before failure'}}); throw Error('listen failed'); }
    handlers[type]=cb;
  }, async () => {
    snapshots++;
    if (snapshots===1) { handlers['nova-push']({payload:{kind:'delta',text:'during failure'}}); throw Error('snapshot failed'); }
    return {transcript_version:0,messages:[]};
  }, {onError:e=>errors.push(e.message), sleep:async ms=>delays.push(ms)});
  assert.deepEqual(errors,['listen failed','snapshot failed']);
  assert.deepEqual(delays,[100,500]);
  assert.deepEqual(events.map(e=>e.payload.text),['before failure','during failure']);
  handlers['chat-event']({payload:{kind:'delta',text:'live'}});
  assert.equal(events.at(-1).payload.text,'live');
  assert.equal(snapshots,2);
})().catch(error=>{console.error(error);process.exitCode=1;});
(async () => {
  const handlers={}, events=[], errors=[], delays=[]; let attempts=0;
  await assert.rejects(connect({dispatch:e=>events.push(e)}, async (type, cb)=>{handlers[type]=cb;}, async ()=>{
    attempts++; handlers['chat-event']({payload:{text:'attempt '+attempts}}); throw Error('offline');
  }, {onError:e=>errors.push(e.message),sleep:async ms=>delays.push(ms)}), /offline/);
  handlers['chat-event']({payload:{text:'after exhaustion'}});
  assert.deepEqual(events.map(e=>e.payload.text), ['attempt 1','attempt 2','attempt 3','after exhaustion']);
  assert.deepEqual(delays,[100,500]); assert.equal(errors.length,3);
})().catch(error=>{console.error(error);process.exitCode=1;});
(async () => {
  const events=[];
  await connect({dispatch:e=>events.push(e)}, async()=>{}, async()=>({transcript_version:1,messages:[{role:'assistant',origin:'reply',chat_id:'stream',text:'partial',lines:[]}]}));
  assert.equal(events[0].payload.kind,'final');
  assert.equal(events[0].payload.text,'partial');
})().catch(error=>{console.error(error);process.exitCode=1;});
