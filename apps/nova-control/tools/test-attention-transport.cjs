const assert = require('node:assert/strict');
const fs = require('node:fs');
const vm = require('node:vm');
const calls = [];
let transport;
const window = {
  __TAURI__: {core:{invoke:async (name, args) => calls.push([name, args])}, event:{listen:async()=>{}}},
  Attention:{mount:(_doc, t) => { transport = t; return Promise.resolve(); }}
};
vm.runInNewContext(fs.readFileSync(require.resolve('../dist/attention-view.js'), 'utf8'),
  {window, document:{body:{dataset:{surface:'widget'}}}, console});
(async () => {
  await transport.answer(7, 'yes');
  await transport.answer(7, {value:'text', values:['a','b'], following:[{value:'x', values:null}]});
  assert.equal(JSON.stringify(calls), JSON.stringify([
    ['attention_answer', {attentionId:7, value:'yes'}],
    ['attention_answer', {attentionId:7, value:'text', values:['a','b'], following:[{value:'x', values:null}]}]
  ]));
})().catch(error => { console.error(error); process.exitCode = 1; });
