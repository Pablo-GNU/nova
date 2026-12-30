(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.Attention = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  const informational = item => item.kind === 'finished' || item.kind === 'failed';
  const visible = item => item.resolved_at == null && (item.kind === 'needs_you' || informational(item));
  function create(transport, onChange = () => {}) {
    let items = new Map(), open = false, error = '', errors = new Map(), message = '', busy = new Set(), revision = 0, refreshId = 0;
    function state() { return {items:[...items.values()], count:items.size, open, error, errors:new Map(errors), message, busy:new Set(busy)}; }
    function itemError(e, action) { const text=String(e), offline=/core error "offline": node (.+?) is offline/.exec(text); return offline ? `El equipo ${offline[1]} no está conectado; no se pudo ${action === 'dismiss' ? 'descartar el aviso' : 'enviar tu respuesta'}.` : text; }
    function reportItemError(id, e, action) { const text = itemError(e, action); if (items.has(id)) errors.set(id, text); else error = text; }
    function notify() { onChange(state()); }
    async function refresh() {
      const start = revision, id = ++refreshId;
      try {
        const list = await transport.list();
        if (id !== refreshId) return;
        if (start !== revision) return refresh();
        items = new Map((list.items || []).filter(visible).map(item => [item.id,item]));
        error = ''; for (const id of errors.keys()) if (!items.has(id)) errors.delete(id); notify();
      } catch (e) { if (id === refreshId) { error = String(e); notify(); } }
    }
    function changed(value) {
      revision++;
      if (value.item) {
        if (!visible(value.item)) items.delete(value.item.id);
        else items.set(value.item.id, value.item);
      }
      for (const id of value.resolved_ids || []) items.delete(id);
      for (const id of errors.keys()) if (!items.has(id)) errors.delete(id);
      notify();
      if ((!value.item && !(value.resolved_ids || []).length) ||
          (Number.isSafeInteger(value.counts?.attention) && value.counts.attention !== items.size)) void refresh();
    }
    async function answer(id, value) {
      if (items.get(id)?.kind !== 'needs_you' || busy.has(id)) return;
      busy.add(id); error = ''; message = ''; errors.delete(id); notify();
      try {
        await transport.answer(id, value);
        revision++; items.delete(id); errors.delete(id); message = 'Notificación respondida.';
      } catch (e) {
        if (/that question was answered or replaced; read the session/i.test(String(e))) {
          await refresh();
          message = 'Esa pregunta ya cambió; te muestro la actual.';
        } else reportItemError(id, e, 'answer');
      }
      finally { busy.delete(id); notify(); }
    }
    async function dismiss(id) {
      if (!items.has(id) || !informational(items.get(id)) || busy.has(id)) return;
      busy.add(id); error = ''; message = ''; notify();
      try {
        await transport.dismiss(id);
        revision++; items.delete(id); errors.delete(id); message = 'Notificación vista.';
      } catch (e) { reportItemError(id, e, 'dismiss'); }
      finally { busy.delete(id); notify(); }
    }
    return {state, refresh, changed, answer, dismiss, open(){open=true;notify();return refresh();}, close(){open=false;notify();}};
  }
  async function mount(doc, transport, listen, options = {}) {
    const badge = doc.getElementById('attention-badge'), dialog = doc.getElementById('attention-dialog');
    const close = doc.getElementById('attention-close'), list = doc.getElementById('attention-items'), status = doc.getElementById('attention-status');
    let previousOpen = false, inputs = new Map(), targetId = null;
    const cards = new Map(), skillProgress = new Map();
    let skillCleanups = [];
    function render(state) {
      for (const cleanup of skillCleanups) cleanup();
      skillCleanups = [];
      const skillIds = new Set(state.items.filter(item => item.kind === 'needs_you' && typeof item.session === 'string' && item.session.startsWith('nova.skill.confirm:')).map(item => item.id));
      for (const id of skillProgress.keys()) if (!skillIds.has(id)) skillProgress.delete(id);
      const activeKeys = new Set(state.items.filter(item => item.kind === 'needs_you' && Array.isArray(item.options) && item.options.length).map(item => `${item.id}:${item.question_id}`));
      for (const key of cards.keys()) if (!activeKeys.has(key)) cards.delete(key);
      const drafts = new Map(); let focused = null;
      for (const [id, input] of inputs) {
        drafts.set(id, input.value);
        if (doc.activeElement === input) focused = {id, start:input.selectionStart, end:input.selectionEnd, direction:input.selectionDirection};
      }
      inputs = new Map();
      badge.hidden = state.count === 0;
      badge.textContent = '⚑ ' + state.count;
      badge.setAttribute('aria-label', state.count + ' notificaciones pendientes');
      dialog.hidden = !state.open;
      if (state.open !== previousOpen) { previousOpen = state.open; if (options.onOpen) options.onOpen(state.open); }
      status.textContent = state.error || state.message;
      list.replaceChildren();
      for (const item of state.items) {
        const row = doc.createElement('section'), heading = doc.createElement('strong'), detail = doc.createElement('p');
        const permissionHeading = item.kind === 'needs_you' && typeof item.session === 'string' &&
          (item.session.startsWith('nova.skill.confirm:') || item.session.startsWith('nova.secret.confirm:'));
        heading.textContent = permissionHeading ? (item.title || 'Nova pide tu permiso') : [item.node, item.session].filter(Boolean).join(' / ');
        detail.textContent = item.detail || item.title || 'Pregunta no disponible';
        if (item.kind === 'needs_you' && typeof item.session === 'string' && item.session.startsWith('nova.skill.confirm:')) {
          detail.className = 'skill-confirm-detail';
          detail.tabIndex = 0;
        }
        row.append(heading);
        const schedule = typeof item.session === 'string' && /^nova\.schedule:([A-Za-z0-9_-]+)$/.exec(item.session);
        if (schedule && options.onSchedule) {
          const button=doc.createElement('button'); button.type='button'; button.className='comic-button'; button.textContent='Ver ejecución';
          button.addEventListener('click',()=>{ view.close(); void options.onSchedule(schedule[1]); }); row.append(button);
        }
        const choices = Array.isArray(item.options) ? item.options : [];
        const useCard = !informational(item) && choices.length && item.question_id && !(typeof item.session === 'string' && item.session.startsWith('nova.')) && typeof window !== 'undefined' && window.QuestionCard && typeof window.QuestionCard.create === 'function';
        if (!useCard || !(item.question?.text || detail.textContent === (item.detail || item.title))) row.append(detail);
        let skillHint = null;
        if (skillIds.has(item.id)) {
          skillHint = doc.createElement('p');
          skillHint.className = 'skill-confirm-hint';
          skillHint.hidden = true;
          row.append(skillHint);
        }
        if (informational(item)) {
          const button = doc.createElement('button'); button.type = 'button'; button.className = 'comic-button'; button.textContent = 'Visto'; button.disabled = state.busy.has(item.id);
          button.addEventListener('click', () => { void view.dismiss(item.id); }); row.append(button);
        } else if (useCard) {
          const key = `${item.id}:${item.question_id}`;
          let card = cards.get(key);
          if (!card) {
            card = window.QuestionCard.create(doc, {frame:false, onSubmit: answer => view.answer(item.id, answer.values === null ? answer.value : answer)});
            cards.set(key, card);
          }
          card.update({key, title:item.detail || item.title, options:item.options, question:item.question});
          if (state.errors.has(item.id)) card.setError(state.errors.get(item.id));
          else card.setBusy(state.busy.has(item.id));
          row.append(card.node);
        } else {
          const placeholder = value => typeof value === 'string' && ['type your answer', 'type something.', 'type something', 'escribe tu respuesta'].includes(value.trim().toLowerCase());
          const custom = option => typeof option === 'string' ? placeholder(option) : option && (placeholder(option.value) || placeholder(option.label));
          for (const option of choices.filter(option => !custom(option))) {
            const value = typeof option === 'string' ? option : option.value;
            const button = doc.createElement('button'); button.type = 'button'; button.className = 'comic-button'; button.textContent = typeof option === 'string' ? option : option.label || value; button.disabled = state.busy.has(item.id);
            button.addEventListener('click', () => { void view.answer(item.id, value); }); row.append(button);
          }
          if (!choices.length || choices.some(custom)) {
            const form = doc.getElementById('attention-free-text').content.firstElementChild.cloneNode(true);
            const input = form.querySelector('input'), button = form.querySelector('button');
            input.placeholder = 'Escribe tu respuesta'; button.className = 'comic-button';
            input.value = drafts.get(item.id) || '';
            inputs.set(item.id, input);
            button.disabled = state.busy.has(item.id);
            form.addEventListener('submit', event => { event.preventDefault(); if (input.value.trim()) void view.answer(item.id, input.value.trim()); }); row.append(form);
          }
        }
        if (state.errors.has(item.id) && !useCard) { const notice=doc.createElement('p'); notice.textContent=state.errors.get(item.id); notice.setAttribute('role','alert'); row.append(notice); }
        list.append(row);
        if (skillHint) {
          const progress = skillProgress.get(item.id) || {scrollTop:0, reached:false};
          skillProgress.set(item.id, progress);
          let active = true, restored = false;
          const update = () => {
            if (!active || !state.open || !detail.clientHeight) return;
            const overflow = detail.scrollHeight > detail.clientHeight;
            if (overflow && detail.scrollHeight - detail.clientHeight - detail.scrollTop <= 8) progress.reached = true;
            skillHint.hidden = !overflow;
            skillHint.textContent = progress.reached ? 'Has leído el texto completo' : 'Sigue más abajo: desliza para leerlo entero';
          };
          const onScroll = () => { if (restored) progress.scrollTop = detail.scrollTop; update(); };
          const schedule = () => {
            if (typeof window !== 'undefined' && typeof window.requestAnimationFrame === 'function') window.requestAnimationFrame(() => {
              if (!active || !state.open || !detail.clientHeight) return;
              if (!restored) { detail.scrollTop = progress.scrollTop; restored = true; }
              update();
            });
          };
          detail.addEventListener('scroll', onScroll);
          if (typeof window !== 'undefined' && window.addEventListener) window.addEventListener('resize', schedule);
          skillCleanups.push(() => {
            active = false;
            if (restored) progress.scrollTop = detail.scrollTop;
            if (detail.removeEventListener) detail.removeEventListener('scroll', onScroll);
            if (typeof window !== 'undefined' && window.removeEventListener) window.removeEventListener('resize', schedule);
          });
          schedule();
        }
        if (state.open && targetId !== null && item.id === targetId) {
          const reduced = typeof window !== 'undefined' && window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
          row.scrollIntoView({block:'center', behavior:reduced ? 'auto' : 'smooth'});
          const control = row.querySelector('button:not(:disabled), input:not(:disabled), select:not(:disabled), textarea:not(:disabled)');
          if (control) control.focus({preventScroll:true});
          targetId = null;
        }
      }
      if (state.open && focused && inputs.has(focused.id)) {
        const input = inputs.get(focused.id); input.focus();
        if (typeof input.setSelectionRange === 'function' && focused.start != null) input.setSelectionRange(focused.start, focused.end, focused.direction);
      }
    }
    const view = create(transport, render);
    const open = view.open;
    view.open = id => { targetId = Number.isSafeInteger(id) ? id : null; return open(); };
    view.openItem = async id => { targetId = null; await open(); if (!view.state().open) return; targetId = Number.isSafeInteger(id) ? id : null; render(view.state()); targetId = null; };
    badge.addEventListener('click', () => view.open());
    close.addEventListener('click', () => view.close());
    doc.addEventListener('keydown', event => { if (event.key === 'Escape' && view.state().open) { event.preventDefault(); view.close(); } });
    doc.addEventListener('visibilitychange', () => {
      if (!doc.hidden) void view.refresh();
    });
    await listen('attention-changed', event => view.changed(event.payload || {}));
    await listen('attention-refresh', () => { void view.refresh(); });
    await view.refresh();
    return view;
  }
  return {create, mount};
});
