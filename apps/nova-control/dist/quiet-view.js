(function (root, factory) {
  const api = factory(root ? root.Quiet : require('./quiet.js'));
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.QuietView = api;
    const {invoke} = root.__TAURI__.core;
    const {listen} = root.__TAURI__.event;
    root.quietView = api.mount(document, api.client(invoke), listen);
    root.quietView.catch(error => console.warn('No se pudo iniciar No molestar', error));
  }
})(typeof window === 'undefined' ? null : window, function (Quiet) {
  'use strict';
  const kinds = ['terminal', 'desktop', 'phone'];
  const labels = ['Placa', 'PC', 'iPhone'];
  const days = ['L', 'M', 'X', 'J', 'V', 'S', 'D'];
  const dayNames = ['lunes', 'martes', 'miércoles', 'jueves', 'viernes', 'sábado', 'domingo'];
  const key = target => typeof target === 'string' ? target : JSON.stringify(target);
  const same = (a, b) => key(a) === key(b);
  const has = (targets, target) => targets.some(item => same(item, target));
  const copy = value => JSON.parse(JSON.stringify(value));

  function client(invoke) {
    return {
      get: () => invoke('quiet_get'),
      set: (targets, on) => invoke('quiet_set', {targets, on}),
      save: schedule => invoke('quiet_schedule_save', {schedule}),
      remove: id => invoke('quiet_schedule_remove', {id}),
    };
  }
  function parseTime(text) {
    const match = /^(\d{1,2}):([0-5]\d)$/.exec(String(text || '').trim());
    if (!match || Number(match[1]) > 23) return null;
    return `${match[1].padStart(2, '0')}:${match[2]}`;
  }
  function validate(draft) {
    const errors = {};
    if (!String(draft.name || '').trim()) errors.name = 'Escribe un nombre';
    if (!draft.days || !draft.days.length) errors.days = 'Elige al menos un día';
    const start = parseTime(draft.start);
    const end = parseTime(draft.end);
    if (!start) errors.start = 'Elige una hora válida';
    if (!end) errors.end = 'Elige una hora válida';
    else if (start === end) errors.end = 'La hora de fin debe ser distinta';
    if (!draft.devices || !draft.devices.length) errors.devices = 'Elige al menos un dispositivo';
    return errors;
  }
  function toggleTarget(targets, target) {
    if (target === 'all') return ['all'];
    const next = targets.filter(item => item !== 'all');
    if (has(next, target)) {
      const remaining = next.filter(item => !same(item, target));
      return remaining.length ? remaining : targets.slice();
    }
    return [...next, target];
  }
  function targetsLabel(targets) {
    return targets.map(target => {
      if (target === 'all') return 'Todos';
      if (target && target.device !== undefined) return 'Dispositivo concreto';
      const index = kinds.indexOf(target && target.kind);
      return labels[index] || 'Dispositivo concreto';
    }).join(', ');
  }
  function manualFrom(snapshot) {
    const state = Object.fromEntries(kinds.map(kind => [kind, false]));
    const devices = new Map();
    for (const rule of snapshot.manual || []) {
      if (rule.target === 'all') {
        kinds.forEach(kind => { state[kind] = rule.on; });
        devices.clear();
      } else if (rule.target && rule.target.kind in state) {
        state[rule.target.kind] = rule.on;
      } else if (rule.target && rule.target.device !== undefined) {
        devices.set(rule.target.device, rule.on);
      }
    }
    let targets = kinds.filter(kind => state[kind]).map(kind => ({kind}));
    if (targets.length === kinds.length) targets = ['all'];
    for (const [device, on] of devices) if (on) targets.push({device});
    return {on: targets.length > 0, targets: targets.length ? copy(targets) : ['all']};
  }
  function manualChange(before, after) {
    if (!before.on && !after.on) return [];
    if (!before.on) return [{targets: copy(after.targets), on: true}];
    if (!after.on) return [{targets: copy(before.targets), on: false}];
    if (has(after.targets, 'all') && !has(before.targets, 'all')) {
      return [{targets: copy(after.targets), on: true}];
    }
    const removed = before.targets.filter(target => !has(after.targets, target));
    const added = after.targets.filter(target => !has(before.targets, target));
    const calls = [];
    if (removed.length) calls.push({targets: copy(removed), on: false});
    if (added.length) calls.push({targets: copy(added), on: true});
    return calls;
  }
  function nowLines(snapshot, now = Date.now()) {
    const states = kinds.map(kind => Quiet.evaluate(snapshot, kind, now));
    const ids = [...(snapshot.manual || []).map(rule => rule.target),
      ...(snapshot.schedules || []).flatMap(schedule => schedule.devices || [])]
      .filter(target => target && target.device).map(target => target.device);
    const specific = ids.some(id => kinds.some(kind => Quiet.evaluate(snapshot, kind, now, id)));
    const lines = states.some(Boolean) ? states.map((state, index) => {
      let text = 'avisa';
      if (state && state.source === 'manual') text = 'en silencio hasta que lo desactives';
      else if (state) text = state.end ? `en silencio hasta las ${state.end}` : 'en silencio';
      return `${labels[index]} · ${text}`;
    }) : [];
    if (specific) lines.push('Algún dispositivo concreto tiene su propio ajuste');
    return lines;
  }
  async function mount(doc, transport, listen, options = {}) {
    const root = doc.getElementById('quiet-list');
    const form = doc.getElementById('quiet-form');
    const field = name => doc.getElementById(`quiet-${name}`);
    let snapshot = null;
    let connected = options.connected !== false;
    let loading = false;
    let busy = false;
    let error = '';
    let draft = null;
    let validation = {};
    let manualSelection = ['all'];
    const confirmDelete = options.confirm || (message => window.confirm(message));
    const el = (tag, text, className) => {
      const node = {
        button: () => doc.createElement('button'),
        div: () => doc.createElement('div'),
        section: () => doc.createElement('section'),
        article: () => doc.createElement('article'),
        h3: () => doc.createElement('h3'),
        p: () => doc.createElement('p'),
        strong: () => doc.createElement('strong'),
        ul: () => doc.createElement('ul'),
        li: () => doc.createElement('li'),
        label: () => doc.createElement('label'),
        span: () => doc.createElement('span'),
      }[tag]();
      if (text !== undefined) node.textContent = text;
      if (className) node.className = className;
      return node;
    };
    const button = (text, action, className = 'comic-button') => {
      const node = el('button', text, className);
      node.type = 'button';
      node.disabled = !connected || busy;
      node.addEventListener('click', action);
      return node;
    };
    function apply(value) {
      const next = value && value.snapshot ? value.snapshot : value;
      if (!next || !Array.isArray(next.schedules) || !Array.isArray(next.manual)) return;
      if (snapshot && Number(next.revision) < Number(snapshot.revision)) return;
      snapshot = copy(next);
      if (manualFrom(snapshot).on) manualSelection = manualFrom(snapshot).targets;
      if (!draft) render();
    }
    async function request(control, action, done) {
      if (busy || !connected) return;
      busy = true;
      control.disabled = true;
      error = '';
      try {
        const result = await action();
        if (result && result.ok === false) throw new Error(result.error?.message || 'Error');
        apply(result);
        if (done) done();
      } catch (reason) {
        error = errorText(reason);
      } finally {
        busy = false;
        control.disabled = !connected;
        render();
      }
    }
    function errorText(reason) {
      const message = reason && reason.message ? reason.message : String(reason);
      if (message.includes('quiet requires protocol minor 15')) {
        return 'Tu Nova todavía no admite este modo.';
      }
      if (/not connected|disconnected|sin conexión|offline/i.test(message)) {
        return 'Sin conexión con Nova';
      }
      return message;
    }
    function switchButton(label, on, action) {
      const node = button(on ? 'Activado' : 'Desactivado', action, 'quiet-switch');
      node.setAttribute('role', 'switch');
      node.setAttribute('aria-label', label);
      node.setAttribute('aria-checked', String(on));
      const track = el('span', undefined, 'quiet-switch-track');
      track.setAttribute('aria-hidden', 'true');
      node.append(track);
      return node;
    }
    function chipSet(targets, change, disabled = false) {
      const box = el('div', undefined, 'quiet-chips');
      if (disabled) box.setAttribute('role', 'list');
      const choices = ['all', ...kinds.map(kind => ({kind})),
        ...targets.filter(target => target && target.device !== undefined)];
      for (const target of choices) {
        const selected = has(targets, target);
        const node = disabled ? el('span', targetsLabel([target]), 'quiet-chip')
          : button(targetsLabel([target]), () => change(target, node), 'quiet-chip');
        node._quietTarget = target;
        if (disabled) {
          node.setAttribute('role', 'listitem');
          node.setAttribute('aria-label', `${targetsLabel([target])}, ${selected ? 'sí' : 'no'}`);
          node.setAttribute('data-selected', String(selected));
        } else node.setAttribute('aria-pressed', String(selected));
        box.append(node);
      }
      return box;
    }
    function dayChips(selected, change, disabled = false) {
      const box = el('div', undefined, 'quiet-chips');
      if (disabled) box.setAttribute('role', 'list');
      days.forEach((day, index) => {
        const on = selected.includes(index + 1);
        const node = disabled ? el('span', day, 'quiet-chip quiet-day')
          : button(day, () => change(index + 1), 'quiet-chip quiet-day');
        node._quietDay = index + 1;
        if (disabled) {
          node.setAttribute('role', 'listitem');
          node.setAttribute('aria-label', `${dayNames[index]}, ${on ? 'sí' : 'no'}`);
          node.setAttribute('data-selected', String(on));
        } else {
          node.setAttribute('aria-label', dayNames[index]);
          node.setAttribute('aria-pressed', String(on));
        }
        box.append(node);
      });
      return box;
    }
    function moveManual(control, after) {
      const before = manualFrom(snapshot);
      const calls = manualChange(before, after);
      manualSelection = copy(after.targets);
      void request(control, async () => {
        let result;
        for (const call of calls) {
          try {
            result = await transport.set(call.targets, call.on);
            apply(result);
          } catch (reason) {
            try { apply(await transport.get()); } catch (_) { /* Keep last snapshot. */ }
            throw reason;
          }
        }
        return result;
      });
    }
    function renderList(container) {
      const heading = el('h3', 'No molestar');
      container.append(heading, el('p',
        'Siguen llegando tus recordatorios, y las peticiones de permiso sin sonido.'));
      const current = manualFrom(snapshot);
      const targets = current.on ? current.targets : manualSelection;
      const manual = el('section', undefined, 'quiet-manual');
      const row = el('div', undefined, 'quiet-row');
      row.append(el('strong', 'No molestar'));
      const toggle = switchButton('No molestar', current.on, () => {
        moveManual(toggle, {on: !current.on, targets});
      });
      row.append(toggle);
      manual.append(row, el('p', 'Hasta que yo lo desactive'), el('strong', 'Dispositivos'));
      manual.append(chipSet(targets, (target, control) => {
        const next = toggleTarget(targets, target);
        if (current.on) moveManual(control, {on: true, targets: next});
        else {
          manualSelection = next;
          render();
        }
      }));
      container.append(manual);
      const lines = nowLines(snapshot, options.now ? options.now() : Date.now());
      if (lines.length) {
        const notice = el('section', undefined, 'quiet-now');
        notice.append(el('strong', 'Ahora'));
        const list = el('ul');
        lines.forEach(line => list.append(el('li', line)));
        notice.append(list);
        container.append(notice);
      }
      const header = el('div', undefined, 'quiet-row');
      header.append(el('h3', 'Horarios'));
      header.append(button('Nuevo horario', () => openEditor(null)));
      container.append(header);
      if (!snapshot.schedules.length) {
        container.append(el('p', 'Todavía no tienes horarios de no molestar.'));
      }
      for (const schedule of snapshot.schedules) {
        const card = el('article', undefined, 'quiet-card');
        card.append(el('strong', schedule.name), el('p', 'Días', 'quiet-label'));
        card.append(dayChips(schedule.days, () => {}, true));
        card.append(el('p', `${schedule.start}–${schedule.end}`, 'quiet-time'));
        card.append(el('p', 'Dispositivos', 'quiet-label'));
        card.append(chipSet(schedule.devices, () => {}, true));
        const actions = el('div', undefined, 'quiet-row');
        const enabled = switchButton(`Activar ${schedule.name}`, schedule.enabled, () => {
          void request(enabled, () => transport.save({...schedule, enabled: !schedule.enabled}));
        });
        actions.append(enabled, button('Editar', () => openEditor(schedule),
          'comic-button quiet-secondary'));
        card.append(actions);
        container.append(card);
      }
    }
    function openEditor(schedule) {
      draft = schedule ? copy(schedule) : {
        id: '', name: '', days: [], start: '', end: '', devices: ['all'], enabled: true,
      };
      validation = {};
      error = '';
      for (const name of ['name', 'start', 'end']) field(name).value = draft[name];
      field('title').textContent = draft.id ? 'Editar horario' : 'Nuevo horario';
      renderEditorChips();
      render();
    }
    function renderEditorChips() {
      field('days').replaceChildren(dayChips(draft.days, day => {
        draft.days = draft.days.includes(day) ? draft.days.filter(item => item !== day)
          : [...draft.days, day].sort((a, b) => a - b);
        for (const node of field('days').children[0].children) {
          node.setAttribute('aria-pressed', String(draft.days.includes(node._quietDay)));
        }
      }));
      field('devices').replaceChildren(chipSet(draft.devices, (target, node) => {
        draft.devices = toggleTarget(draft.devices, target);
        const box = field('devices').children[0];
        for (const chip of box.children) {
          const choice = chip._quietTarget;
          chip.setAttribute('aria-pressed', String(has(draft.devices, choice)));
        }
      }));
    }
    function render() {
      if (!root) return;
      const container = el('div', undefined, 'quiet-view');
      if (loading) container.append(el('p', 'Cargando…'));
      field('status').textContent = !connected ? 'Sin conexión con Nova' : error;
      form.hidden = !draft;
      if (draft) {
        for (const name of ['name', 'days', 'start', 'end', 'devices']) {
          field(`${name}-error`).textContent = validation[name] || '';
        }
        field('delete').hidden = !draft.id;
        for (const name of ['name', 'start', 'end', 'back', 'save', 'delete']) {
          field(name).disabled = !connected || busy;
        }
        for (const name of ['days', 'devices']) {
          for (const group of field(name).children) {
            for (const chip of group.children) chip.disabled = !connected || busy;
          }
        }
      }
      if (snapshot && !draft) renderList(container);
      root.hidden = !!draft;
      const previous = root.querySelectorAll ? [...root.querySelectorAll('button')] : [];
      const index = previous.indexOf(doc.activeElement);
      const active = index < 0 ? null : previous[index];
      const label = active && (active.getAttribute('aria-label') || active.textContent);
      root.replaceChildren(container);
      if (label && root.querySelectorAll) {
        const next = [...root.querySelectorAll('button')];
        const match = next.find(node => (node.getAttribute('aria-label') || node.textContent) === label);
        if (match && !match.disabled) match.focus();
      }
    }
    async function open() {
      loading = true;
      error = '';
      render();
      try {
        const result = await transport.get();
        if (result && result.ok === false) throw new Error(result.error?.message || 'Error');
        apply(result);
      } catch (reason) {
        error = connected ? errorText(reason) : '';
      } finally {
        loading = false;
        render();
      }
    }
    function setConnected(value) {
      connected = !!value;
      render();
    }
    for (const name of ['name', 'start', 'end']) {
      field(name).addEventListener('input', () => { if (draft) draft[name] = field(name).value; });
    }
    field('back').addEventListener('click', () => { draft = null; error = ''; render(); });
    form.addEventListener('submit', event => {
      event.preventDefault();
      validation = validate(draft);
      if (Object.keys(validation).length) { render(); return; }
      const schedule = {...draft, name: draft.name.trim(), start: parseTime(draft.start),
        end: parseTime(draft.end)};
      void request(field('save'), () => transport.save(schedule), () => { draft = null; });
    });
    field('delete').addEventListener('click', () => {
      if (!draft.id || !confirmDelete('¿Borrar este horario de no molestar?')) return;
      void request(field('delete'), () => transport.remove(draft.id), () => { draft = null; });
    });
    await listen('quiet-changed', event => apply(event.payload && event.payload.snapshot));
    render();
    return {open, setConnected};
  }
  return {client, parseTime, validate, toggleTarget, targetsLabel, nowLines, manualFrom,
    manualChange, mount};
});
