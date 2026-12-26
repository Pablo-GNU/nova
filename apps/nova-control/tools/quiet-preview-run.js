(async () => {
  const state = new URLSearchParams(location.search).get('state') || 'empty';
  const schedules = state === 'empty' ? [] : [
    {id: '1', name: 'Entre semana', days: [1, 3, 5], start: '00:00', end: '07:30',
      devices: [{kind: 'terminal'}, {kind: 'phone'}], enabled: true},
    {id: '2', name: 'Fin de semana', days: [6, 7], start: '00:30', end: '05:00',
      devices: ['all'], enabled: true},
  ];
  let snapshot = {version: 1, tz: 'Europe/Madrid', schedules,
    manual: state === 'active' ? [{target: {kind: 'phone'}, on: true}] : [], skips: [],
    state: {active: false}, revision: 1};
  const listeners = {};
  const clone = value => JSON.parse(JSON.stringify(value));
  const invoke = async (command, args = {}) => {
    if (command === 'quiet_set') {
      for (const target of args.targets) {
        if (target === 'all') snapshot.manual = [];
        snapshot.manual.push({target, on: args.on});
      }
    } else if (command === 'quiet_schedule_save') {
      const schedule = clone(args.schedule);
      if (!schedule.id) schedule.id = String(Date.now());
      const index = snapshot.schedules.findIndex(item => item.id === schedule.id);
      if (index < 0) snapshot.schedules.push(schedule);
      else snapshot.schedules[index] = schedule;
    } else if (command === 'quiet_schedule_remove') {
      snapshot.schedules = snapshot.schedules.filter(item => item.id !== args.id);
    }
    if (command !== 'quiet_get') {
      snapshot.revision++;
      if (listeners['quiet-changed']) {
        listeners['quiet-changed']({payload: {snapshot: clone(snapshot)}});
      }
    }
    return clone(snapshot);
  };
  window.__TAURI__ = {core: {invoke}, event: {listen: async (name, fn) => {
    listeners[name] = fn;
    return () => {};
  }}};
  const html = await (await fetch('index.html')).text();
  const source = new DOMParser().parseFromString(html, 'text/html');
  const dialog = source.getElementById('settings-dialog');
  document.getElementById('preview').append(dialog);
  dialog.hidden = false;
  for (const panel of dialog.querySelectorAll('[role=tabpanel]')) {
    panel.hidden = panel.id !== 'settings-panel-quiet';
  }
  for (const tab of dialog.querySelectorAll('[role=tab]')) {
    tab.setAttribute('aria-selected', String(tab.id === 'settings-tab-quiet'));
  }
  const load = src => new Promise((resolve, reject) => {
    const script = document.createElement('script');
    script.src = src;
    script.onload = resolve;
    script.onerror = reject;
    document.head.append(script);
  });
  await load('quiet.js');
  await load('quiet-view.js');
  const view = await window.quietView;
  await view.open();
  if (state === 'edit') {
    const edit = [...document.querySelectorAll('#quiet-list button')]
      .find(button => button.textContent === 'Editar');
    if (edit) edit.click();
  }
})();
