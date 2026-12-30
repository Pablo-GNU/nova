const assert = require('node:assert/strict');
const {parseCron, toCron, describe, nextText, agoText, runState} = require('../dist/schedule-time.js');
let total = 0;
function equal(actual, expected) { assert.deepEqual(actual, expected); total++; }
const forms = [
  ...[5,10,15,20,30].map(every => [`*/${every} * * * *`, {kind:'every', every, unit:'minutes'}]),
  ['0 * * * *', {kind:'every', every:1, unit:'hours'}],
  ...[2,3,4,6,8,12].map(every => [`0 */${every} * * *`, {kind:'every', every, unit:'hours'}]),
  ['30 7 * * *', {kind:'daily', time:'07:30'}],
  ['0 0 * * 1,3,5', {kind:'days', days:[1,3,5], time:'00:00'}],
  ['0 3 * * 0', {kind:'days', days:[7], time:'03:00'}]
];
for (const [cron, value] of forms) { equal(parseCron(cron), value); equal(toCron(value), cron); equal(parseCron(toCron(parseCron(cron))), value); }
for (const [cron, days] of [['30 7 * * MON-FRI',[1,2,3,4,5]],['30 7 * * 6,7,0',[6,7]],['30 7 * * SUN,TUE-THU',[2,3,4,7]]]) {
  const value = {kind:'days', days, time:'07:30'}; equal(parseCron(cron), value); equal(parseCron(toCron(value)), value);
}
for (const cron of ['*/7 * * * *','60 7 * * *','0 24 * * *','0 7 1 * *','0 7 * * FRI-MON','0 7 * * 8']) equal(parseCron(cron), {kind:'cron',cron});
for (const value of [{kind:'daily',time:'24:00'},{kind:'daily',time:'7:00'},{kind:'days',time:'07:00',days:[]},{kind:'days',time:'07:00',days:[0]},{kind:'every',unit:'minutes',every:7},{kind:'every',unit:'hours',every:5},{kind:'cron',cron:'0 7 * *'},{kind:'otro'}]) { assert.throws(() => toCron(value), Error); total++; }
equal(toCron({kind:'cron',cron:'x y z a b'}), 'x y z a b');
for (const [cron, text] of [['*/30 * * * *','Cada 30 minutos'],['0 * * * *','Cada hora'],['0 */2 * * *','Cada 2 horas'],['30 7 * * *','Todos los días a las 07:30'],['30 7 * * 1-5','De lunes a viernes a las 07:30'],['0 10 * * 6,0','Fines de semana a las 10:00'],['0 3 * * 0','Domingos a las 03:00'],['30 7 * * 1,3,5','Lunes, miércoles y viernes a las 07:30'],['0 7 1 * *','Horario personalizado']]) equal(describe(cron), text);
const sec = s => Date.parse(s) / 1000;
const now = Date.parse('2025-01-08T11:00:00Z');
for (const [time, text] of [[null,'Sin programar'],[NaN,'Sin programar'],[sec('2025-01-08T12:00:00Z'),'Próxima: hoy, 13:00'],[sec('2025-01-09T06:30:00Z'),'Próxima: mañana, 07:30'],[sec('2025-01-12T02:00:00Z'),'Próxima: domingo, 03:00'],[sec('2025-01-14T06:30:00Z'),'Próxima: martes, 07:30'],[sec('2025-01-15T06:30:00Z'),'Próxima: 15 de enero, 07:30']]) equal(nextText(time, now), text);
for (const [time, text] of [[sec('2025-01-08T10:59:30Z'),'ahora mismo'],[sec('2025-01-08T10:48:00Z'),'hace 12 min'],[sec('2025-01-08T08:00:00Z'),'hace 3 h'],[sec('2025-01-07T12:05:00Z'),'ayer, 13:05'],[sec('2024-12-28T12:05:00Z'),'28 de diciembre, 13:05'],[null,'Sin programar']]) equal(agoText(time, now), text);
for (const [base, target, next, ago] of [
 ['2025-01-08T22:59:00Z','2025-01-08T23:01:00Z','Próxima: mañana, 00:01','ayer, 23:59'],
 ['2025-03-29T22:59:00Z','2025-03-29T23:01:00Z','Próxima: mañana, 00:01','ayer, 23:59'],
 ['2025-03-30T00:30:00Z','2025-03-30T01:30:00Z','Próxima: hoy, 03:30','hace 1 h'],
 ['2025-10-25T21:59:00Z','2025-10-25T22:01:00Z','Próxima: mañana, 00:01','ayer, 23:59'],
 ['2025-10-26T00:30:00Z','2025-10-26T01:30:00Z','Próxima: hoy, 02:30','hace 1 h']
]) { equal(nextText(sec(target),Date.parse(base)),next); equal(agoText(sec(base),Date.parse(target)),ago); }
for (const [run, state] of [[null,{icon:'none',text:'Todavía no se ha ejecutado'}],[{status:'ok',output:'  Sin novedades.  '},{icon:'dash',text:'Sin novedades'}],[{status:'ok',output:'Listo'},{icon:'check',text:'Completada'}],[{status:'error',error:'Error concreto'},{icon:'error',text:'Error concreto'}],[{status:'error'},{icon:'error',text:'Ha fallado'}],[{status:'skipped'},{icon:'skipped',text:'Omitida'}],[{status:'running'},{icon:'running',text:'En curso'}]]) equal(runState(run), state);
console.log(`${total} comprobaciones de horarios superadas`);
