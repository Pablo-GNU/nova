const assert = require('node:assert/strict');
const {client} = require('../dist/schedules.js');
(async () => {
  const calls = [];
  const api = client(async (...args) => { calls.push(args); return {ok: true}; });
  await api.list();
  await api.upsert({name: 'Prueba'});
  await api.delete('t1');
  await api.enable('t1', true);
  await api.runNow('t1');
  await api.runs('t1', 10);
  assert.deepEqual(calls, [
    ['schedule_list'], ['schedule_upsert', {task: {name: 'Prueba'}}],
    ['schedule_delete', {id: 't1'}], ['schedule_enable', {id: 't1', enabled: true}],
    ['schedule_run_now', {id: 't1'}], ['schedule_runs', {id: 't1', limit: 10}]
  ]);
  console.log('schedule bridge arguments passed');
})().catch(error => { console.error(error); process.exitCode = 1; });
