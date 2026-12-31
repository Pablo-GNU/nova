(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.ScheduleTime = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  const minutes = [5, 10, 15, 20, 30], hours = [1, 2, 3, 4, 6, 8, 12];
  const names = ['domingo', 'lunes', 'martes', 'miércoles', 'jueves', 'viernes', 'sábado'];
  const cronNames = ['SUN', 'MON', 'TUE', 'WED', 'THU', 'FRI', 'SAT'];
  const pad = n => String(n).padStart(2, '0');
  function dayNumber(s) {
    const upper = s.toUpperCase();
    if (cronNames.includes(upper)) return cronNames.indexOf(upper);
    return /^[0-7]$/.test(s) ? Number(s) : null;
  }
  function parseDays(field) {
    const result = new Set();
    for (const part of field.split(',')) {
      const ends = part.split('-');
      if (ends.length > 2 || ends.some(s => !s)) return null;
      const start = dayNumber(ends[0]), end = ends.length === 2 ? dayNumber(ends[1]) : start;
      if (start === null || end === null || start > end) return null;
      for (let d = start; d <= end; d++) result.add(d === 0 ? 7 : d);
    }
    return [...result].sort((a, b) => a - b);
  }
  function parseCron(cron) {
    const fallback = {kind:'cron', cron};
    if (typeof cron !== 'string') return fallback;
    const f = cron.trim().split(/\s+/);
    if (f.length !== 5) return fallback;
    let match;
    if ((match = /^\*\/(\d+)$/.exec(f[0])) && f.slice(1).every(x => x === '*') && minutes.includes(Number(match[1]))) return {kind:'every', every:Number(match[1]), unit:'minutes'};
    if (f[0] === '0' && f.slice(2).every(x => x === '*')) {
      if (f[1] === '*') return {kind:'every', every:1, unit:'hours'};
      match = /^\*\/(\d+)$/.exec(f[1]);
      if (match && hours.slice(1).includes(Number(match[1]))) return {kind:'every', every:Number(match[1]), unit:'hours'};
    }
    if (!/^\d+$/.test(f[0]) || !/^\d+$/.test(f[1]) || Number(f[0]) > 59 || Number(f[1]) > 23 || f[2] !== '*' || f[3] !== '*') return fallback;
    const time = `${pad(Number(f[1]))}:${pad(Number(f[0]))}`;
    if (f[4] === '*') return {kind:'daily', time};
    const days = parseDays(f[4]);
    return days && days.length ? {kind:'days', days, time} : fallback;
  }
  function toCron(value) {
    if (!value || typeof value !== 'object') throw new Error('Horario inválido');
    if (value.kind === 'cron') {
      if (typeof value.cron !== 'string' || value.cron.trim().split(/\s+/).length !== 5) throw new Error('Cron inválido');
      return value.cron;
    }
    if (value.kind === 'every') {
      if (value.unit === 'minutes' && minutes.includes(value.every)) return `*/${value.every} * * * *`;
      if (value.unit === 'hours' && hours.includes(value.every)) return value.every === 1 ? '0 * * * *' : `0 */${value.every} * * *`;
      throw new Error('Intervalo inválido');
    }
    if (value.kind !== 'daily' && value.kind !== 'days') throw new Error('Horario inválido');
    if (typeof value.time !== 'string' || !/^(?:[01]\d|2[0-3]):[0-5]\d$/.test(value.time)) throw new Error('Hora inválida');
    const [h, m] = value.time.split(':').map(Number);
    if (value.kind === 'daily') return `${m} ${h} * * *`;
    if (!Array.isArray(value.days) || !value.days.length || value.days.some(d => !Number.isInteger(d) || d < 1 || d > 7)) throw new Error('Días inválidos');
    return `${m} ${h} * * ${[...new Set(value.days)].sort((a,b) => a-b).map(d => d === 7 ? 0 : d).join(',')}`;
  }
  function describe(cron) {
    const value = parseCron(cron);
    if (value.kind === 'cron') return 'Horario personalizado';
    if (value.kind === 'every') return value.unit === 'minutes' ? `Cada ${value.every} minutos` : value.every === 1 ? 'Cada hora' : `Cada ${value.every} horas`;
    if (value.kind === 'daily') return `Todos los días a las ${value.time}`;
    const key = value.days.join(',');
    if (key === '1,2,3,4,5') return `De lunes a viernes a las ${value.time}`;
    if (key === '6,7') return `Fines de semana a las ${value.time}`;
    const labels = value.days.map(d => names[d % 7]);
    let label = labels.length === 1 ? labels[0] + 's' : labels.slice(0, -1).join(', ') + ' y ' + labels[labels.length - 1];
    label = label[0].toUpperCase() + label.slice(1);
    return `${label} a las ${value.time}`;
  }
  const zone = typeof window !== 'undefined' ? window.TimeZone : require('./time-zone.js');
  let formatter, formatterZone;
  function getFormatter() {
    const current = zone ? zone.get() : 'Europe/Madrid';
    if (formatterZone !== current) { formatterZone = current; formatter = new Intl.DateTimeFormat('es-ES', {timeZone:current, year:'numeric', month:'numeric', day:'numeric', hour:'2-digit', minute:'2-digit', hourCycle:'h23'}); }
    return formatter;
  }
  const months = ['enero','febrero','marzo','abril','mayo','junio','julio','agosto','septiembre','octubre','noviembre','diciembre'];
  function parts(ms) {
    if (!Number.isFinite(ms) || !Number.isFinite(new Date(ms).getTime())) return null;
    const p = Object.fromEntries(getFormatter().formatToParts(new Date(ms)).map(x => [x.type, x.value]));
    const day = Date.UTC(Number(p.year), Number(p.month)-1, Number(p.day)) / 86400000;
    return {day, date:`${Number(p.day)} de ${months[Number(p.month)-1]}`, time:`${p.hour}:${p.minute}`, weekday:names[new Date(day * 86400000).getUTCDay()]};
  }
  function nextText(unixSeconds, nowMs = Date.now()) {
    if (typeof unixSeconds !== 'number' || !Number.isFinite(unixSeconds)) return 'Sin programar';
    const target = parts(unixSeconds * 1000), now = parts(nowMs);
    if (!target || !now) return 'Sin programar';
    const diff = target.day - now.day;
    const label = diff === 0 ? 'hoy' : diff === 1 ? 'mañana' : diff > 1 && diff <= 6 ? target.weekday : target.date;
    return `Próxima: ${label}, ${target.time}`;
  }
  function agoText(unixSeconds, nowMs = Date.now()) {
    if (typeof unixSeconds !== 'number' || !Number.isFinite(unixSeconds)) return 'Sin programar';
    const target = parts(unixSeconds * 1000), now = parts(nowMs);
    if (!target || !now) return 'Sin programar';
    const elapsed = Math.max(0, (nowMs - unixSeconds * 1000) / 1000), diff = now.day - target.day;
    if (diff === 0) {
      if (elapsed < 60) return 'ahora mismo';
      if (elapsed < 3600) return `hace ${Math.floor(elapsed / 60)} min`;
      return `hace ${Math.floor(elapsed / 3600)} h`;
    }
    return `${diff === 1 ? 'ayer' : target.date}, ${target.time}`;
  }
  function runState(run) {
    if (!run) return {icon:'none', text:'Todavía no se ha ejecutado'};
    if (run.status === 'ok') return typeof run.output === 'string' && run.output.trim().replace(/\.$/, '') === 'Sin novedades' ? {icon:'dash', text:'Sin novedades'} : {icon:'check', text:'Completada'};
    if (run.status === 'error') return {icon:'error', text:run.error || 'Ha fallado'};
    if (run.status === 'skipped') return {icon:'skipped', text:'Omitida'};
    if (run.status === 'running') return {icon:'running', text:'En curso'};
    return {icon:'none', text:'Todavía no se ha ejecutado'};
  }
  return {parseCron, toCron, describe, nextText, agoText, runState};
});
