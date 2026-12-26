(function(root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) {
    module.exports = api;
  }
  if (root) {
    root.Quiet = api;
  }
})(typeof window === 'undefined' ? null : window, function() {
  const key = 'nova.quiet.snapshot';
  const listeners = new Set();
  let snapshot = null;
  let options = {connected: false, deviceId: '', kind: ''};
  let timer = null;
  let lastAnswer = false;

  function valid(value) {
    return value && typeof value === 'object' && typeof value.tz === 'string'
      && Array.isArray(value.schedules) && Array.isArray(value.manual)
      && Array.isArray(value.skips) && value.state && typeof value.state.active === 'boolean';
  }

  function matches(target, kind, deviceId) {
    return target === 'all' || !!target && typeof target === 'object'
      && (target.kind === kind || !!deviceId && target.device === deviceId);
  }

  function parts(snapshot, now) {
    try {
      const formatter = new Intl.DateTimeFormat('en-GB', {
        timeZone: snapshot.tz,
        weekday: 'short',
        hour: '2-digit',
        minute: '2-digit',
        hourCycle: 'h23',
      });
      const values = Object.fromEntries(formatter.formatToParts(new Date(now))
        .map(part => [part.type, part.value]));
      const day = ['Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat', 'Sun'].indexOf(values.weekday) + 1;
      return {day, minute: Number(values.hour) * 60 + Number(values.minute)};
    } catch (error) {
      return null;
    }
  }

  function minutes(value) {
    if (typeof value !== 'string' || !/^\d\d:\d\d$/.test(value)) {
      return NaN;
    }
    const [hour, minute] = value.split(':').map(Number);
    return hour < 24 && minute < 60 ? hour * 60 + minute : NaN;
  }

  function evaluate(snapshot, kind, now = Date.now(), deviceId = '') {
    if (!snapshot) {
      return null;
    }
    const matchesTarget = target => matches(target, kind, deviceId);
    for (let i = snapshot.manual.length - 1; i >= 0; i--) {
      const rule = snapshot.manual[i];
      if (rule && matchesTarget(rule.target)) {
        if (rule.on) {
          return {source: 'manual'};
        }
        break;
      }
    }
    const local = parts(snapshot, now);
    if (!local) {
      return null;
    }
    for (const schedule of snapshot.schedules) {
      if (!schedule || !schedule.enabled || !Array.isArray(schedule.devices)
          || !schedule.devices.some(matchesTarget) || !Array.isArray(schedule.days)) {
        continue;
      }
      const start = minutes(schedule.start);
      const end = minutes(schedule.end);
      const crosses = start > end;
      const previous = local.day === 1 ? 7 : local.day - 1;
      const inWindow = crosses
        ? (local.minute >= start && schedule.days.includes(local.day))
          || (local.minute < end && schedule.days.includes(previous))
        : local.minute >= start && local.minute < end && schedule.days.includes(local.day);
      const skipped = snapshot.skips.some(skip => skip && skip.schedule_id === schedule.id
        && matchesTarget(skip.target) && skip.until_ms > now);
      if (inWindow && !skipped) {
        return {source: 'schedule', end: schedule.end};
      }
    }
    return null;
  }

  function current(now) {
    if (!snapshot) {
      return null;
    }
    if (options.connected) {
      return snapshot.state.active ? snapshot.state : null;
    }
    return evaluate(snapshot, options.kind, now, options.deviceId);
  }

  function isQuiet(now = Date.now()) {
    return !!current(Number(now));
  }

  function describe(now = Date.now()) {
    const state = current(Number(now));
    if (!state) {
      return '';
    }
    if (state.source === 'manual') {
      return 'No molestar activado a mano';
    }
    let end = state.end;
    if (!end && state.until_ms != null && snapshot) {
      try {
        end = new Intl.DateTimeFormat('en-GB', {
          timeZone: snapshot.tz,
          hour: '2-digit',
          minute: '2-digit',
          hourCycle: 'h23',
        }).format(new Date(state.until_ms));
      } catch (error) {
        end = null;
      }
    }
    return end ? `No molestar hasta las ${end}` : 'No molestar';
  }

  function notify() {
    for (const listener of listeners) {
      listener();
    }
  }

  function tick() {
    const answer = isQuiet();
    if (answer !== lastAnswer) {
      lastAnswer = answer;
      notify();
    }
    if (listeners.size) {
      timer = setTimeout(tick, 60000 - Date.now() % 60000);
      if (timer && typeof timer.unref === 'function') {
        timer.unref();
      }
    }
  }

  function subscribe(listener) {
    listeners.add(listener);
    if (!timer) {
      lastAnswer = isQuiet();
      timer = setTimeout(tick, 60000 - Date.now() % 60000);
      if (timer && typeof timer.unref === 'function') {
        timer.unref();
      }
    }
    return function() {
      listeners.delete(listener);
      if (!listeners.size && timer) {
        clearTimeout(timer);
        timer = null;
      }
    };
  }

  function load() {
    const before = JSON.stringify(snapshot);
    const previousAnswer = isQuiet();
    try {
      const value = JSON.parse(localStorage.getItem(key));
      if (valid(value)) {
        snapshot = value;
      }
    } catch (error) {
      // Storage may be unavailable or contain corrupt data.
    }
    lastAnswer = isQuiet();
    if (before !== JSON.stringify(snapshot) || previousAnswer !== lastAnswer) {
      notify();
    }
    return snapshot;
  }

  function apply(value, nextOptions) {
    const before = JSON.stringify(snapshot);
    const previousAnswer = isQuiet();
    snapshot = valid(value) ? JSON.parse(JSON.stringify(value)) : null;
    options = {...options, ...nextOptions};
    try {
      localStorage.setItem(key, JSON.stringify(snapshot));
    } catch (error) {
      // Offline evaluation still works when storage is unavailable.
    }
    lastAnswer = isQuiet();
    if (before !== JSON.stringify(snapshot) || previousAnswer !== lastAnswer) {
      notify();
    }
  }

  load();
  return {apply, load, isQuiet, subscribe, describe, evaluate};
});
