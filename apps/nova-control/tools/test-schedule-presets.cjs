const assert = require('node:assert/strict');
const {presetToCron, cronToPreset} = require('../dist/schedules.js');
for (const [preset, cron] of [
  [{kind:'daily',time:'07:05'},'5 7 * * *'],
  [{kind:'weekdays',time:'23:59'},'59 23 * * 1-5'],
  ...Array.from({length:7},(_,day)=>[{kind:'weekly',time:'00:00',day},`0 0 * * ${day}`]),
  [{kind:'advanced',cron:'*/15 8-18 * * 1-5'},'*/15 8-18 * * 1-5']
]) {
  assert.equal(presetToCron(preset),cron);
  assert.deepEqual(cronToPreset(cron),preset);
}
for (const bad of [{kind:'daily',time:'24:00'},{kind:'daily',time:'7:00'},{kind:'weekly',time:'07:00',day:7},{kind:'advanced',cron:'0 7 * *'},{kind:'other',time:'07:00'}]) assert.throws(()=>presetToCron(bad));
assert.deepEqual(cronToPreset('0 7 1 * *'),{kind:'advanced',cron:'0 7 1 * *'});
console.log('schedule preset cron round trips passed');
