(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.Schedules = api;
    const {invoke} = root.__TAURI__.core, {listen} = root.__TAURI__.event;
    root.schedulesView = api.mount(document, api.client(invoke), listen);
    root.schedulesView.catch(error => console.warn('No se pudieron iniciar las tareas', error));
  }
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  const ScheduleTime = typeof window !== 'undefined' ? window.ScheduleTime : require('./schedule-time.js');
  const TaskEditor = typeof window !== 'undefined' ? window.TaskEditor : require('./task-editor.js');
  function client(invoke) {
    return {
      list: () => invoke('schedule_list'),
      upsert: task => invoke('schedule_upsert', {task}),
      delete: id => invoke('schedule_delete', {id}),
      enable: (id, enabled) => invoke('schedule_enable', {id, enabled}),
      runNow: id => invoke('schedule_run_now', {id}),
      runs: (id, limit) => invoke('schedule_runs', {id, limit}),
      voiceTargetsGet: () => invoke('voice_targets_get'),
      voiceGroupPut: ({id,name,devices}) => invoke('voice_group_put', {id,name,devices}),
      voiceGroupDelete: id => invoke('voice_group_delete', {id})
    };
  }
  function presetToCron(preset) {
    if (preset.kind === 'advanced') {
      const cron=String(preset.cron || '').trim();
      if (cron.split(/\s+/).length !== 5) throw new Error('El cron debe tener cinco campos.');
      return cron;
    }
    const match=/^([01]\d|2[0-3]):([0-5]\d)$/.exec(preset.time || '');
    if (!match) throw new Error('Elige una hora válida.');
    let day;
    if (preset.kind === 'daily') day='*';
    else if (preset.kind === 'weekdays') day='1-5';
    else if (preset.kind === 'weekly' && Number.isInteger(preset.day) && preset.day >= 0 && preset.day <= 6) day=String(preset.day);
    else throw new Error('Elige una programación válida.');
    return `${Number(match[2])} ${Number(match[1])} * * ${day}`;
  }
  function cronToPreset(cron) {
    const original=String(cron || '').trim(), fields=original.split(/\s+/);
    if (fields.length === 5 && /^\d{1,2}$/.test(fields[0]) && /^\d{1,2}$/.test(fields[1]) && Number(fields[0]) < 60 && Number(fields[1]) < 24 && fields[2] === '*' && fields[3] === '*') {
      const time=`${fields[1].padStart(2,'0')}:${fields[0].padStart(2,'0')}`;
      if (fields[4] === '*') return {kind:'daily',time};
      if (fields[4] === '1-5') return {kind:'weekdays',time};
      if (/^[0-6]$/.test(fields[4])) return {kind:'weekly',time,day:Number(fields[4])};
    }
    return {kind:'advanced',cron:original};
  }
  async function mount(doc, transport, listen, options = {}) {
    const el = id => doc.getElementById(id);
    const dialog=el('schedules-dialog'), title=el('schedules-title'), status=el('schedules-status');
    const items=el('schedules-items'), back=el('schedules-back');
    let tasks=[], selected=null, runs=[], loadingRuns=false, revision=0, detailRevision=0, active=null, controlId=null, targetRun=null, voiceData=null, voiceRevision=0;
    const voiceTargets=()=>[...voiceData.groups.map(g=>({...g,kind:'group'})),...voiceData.devices.map(d=>({...d,kind:'device',this_device:d.id===controlId}))];
    let groupsView=null;
    function applyVoiceData(data) {
      if (!data || !Array.isArray(data.devices) || !Array.isArray(data.groups)) return false;
      voiceData={devices:data.devices,groups:data.groups}; voiceRevision++;
      groupsView?.setData(voiceData); active?.editor.setTargets(voiceTargets()); render(); return true;
    }
    async function loadVoiceData() {
      if (typeof transport.voiceTargetsGet!=='function') return null;
      const before=voiceRevision;
      try { const result=await transport.voiceTargetsGet(); if (result?.ok===false) throw new Error('voice targets unavailable'); if (before===voiceRevision) applyVoiceData(result); return voiceData; }
      catch (_) { return null; }
    }
    if (typeof window!=='undefined' && window.VoiceGroups) {
      groupsView=window.VoiceGroups.create({doc,load:loadVoiceData,put:async value=>{const result=await transport.voiceGroupPut(value); if (result?.ok===false) throw new Error(result.error?.message || 'No se pudo guardar el grupo.'); return result;},remove:async id=>{const result=await transport.voiceGroupDelete(id); if (result?.ok===false) throw new Error(result.error?.message || 'No se pudo borrar el grupo.'); return result;},onChange:applyVoiceData});
      groupsView.element.hidden=true;
    }
    const pendingRuns=new Set(), expandedRuns=new Set();
    const confirmDelete=options.confirm || (message=>window.confirm(message));
    const element = (tag, text, className) => {
      const node=({button:()=>doc.createElement('button'),span:()=>doc.createElement('span'),p:()=>doc.createElement('p'),section:()=>doc.createElement('section'),div:()=>doc.createElement('div'),header:()=>doc.createElement('header'),h4:()=>doc.createElement('h4'),small:()=>doc.createElement('small'),pre:()=>doc.createElement('pre'),option:()=>doc.createElement('option')})[tag]();
      if (text !== undefined) node.textContent=text;
      if (className) node.className=className;
      return node;
    };
    const button = (text, fn) => {
      const node=element('button',text,'comic-button'); node.type='button'; node.addEventListener('click',fn); return node;
    };
    function check(result) {
      if (!result || result.ok !== true) throw new Error(result?.error?.message || 'No se pudo completar la operación.');
      return result;
    }
    function time(value) {
      if (!Number.isFinite(value)) return 'Sin fecha';
      return new Date(value * 1000).toLocaleString('es-ES', {timeZone:typeof window !== 'undefined' && window.TimeZone ? window.TimeZone.get() : 'Europe/Madrid'});
    }
    function chip(run) {
      const labels={ok:'Completada',error:'Error',running:'En curso',skipped:'Omitida'};
      return element('span',`${labels[run.status] || run.status}${run.delayed ? ' · con retraso' : ''}`,'schedule-chip');
    }
    async function action(fn) {
      try { status.textContent=''; return check(await fn()); }
      catch (error) { status.textContent=error?.message || String(error); return null; }
    }
    function icon(path, className='task-icon') {
      const svg=doc.createElementNS('http://www.w3.org/2000/svg','svg');
      svg.setAttribute('viewBox','0 0 24 24'); svg.setAttribute('aria-hidden','true'); svg.setAttribute('class',className);
      const shape=doc.createElementNS('http://www.w3.org/2000/svg','path'); shape.setAttribute('d',path); svg.append(shape); return svg;
    }
    const icons={clock:'M12 2a10 10 0 1 0 0 20 10 10 0 0 0 0-20zM12 5v7l5 3',note:'M5 2h14v20H5zM8 7h8M8 11h8M8 15h6',chat:'M3 4h18v13H9l-5 4v-4H3z',phone:'M7 2h10v20H7zM10 19h4',device:'M3 4h18v13H3zM12 17v4M7 21h10',check:'M4 12l5 5L20 6',dash:'M5 12h14',error:'M12 4v11m0 4h.01',running:'M12 3a9 9 0 1 0 9 9M12 6v6l4 2',skipped:'M4 12h16M15 7l5 5-5 5',none:'M5 12h14'};
    function stateLine(run) {
      const state=ScheduleTime.runState(run), line=element('span',undefined,'task-state');
      line.append(icon(icons[state.icon] || icons.none),element('span',state.text)); return line;
    }
    function taskCard(task) {
      const card=element('section',undefined,'task-card'), header=element('header',undefined,'task-card-head');
      const toggle=button(task.enabled ? 'Activada' : 'Desactivada',async()=>{
        const desired=!task.enabled, before=revision; toggle.disabled=true;
        const result=await action(()=>transport.enable(task.id,desired)); toggle.disabled=false;
        if (result && before===revision) { tasks=tasks.map(value=>value.id===task.id ? {...value,enabled:desired} : value); render(); }
      });
      toggle.className='task-switch'; toggle.textContent='';
      const track=element('span',undefined,'task-switch-track'); track.setAttribute('aria-hidden','true');
      toggle.append(track,element('span',task.enabled ? 'Activada' : 'Desactivada'));
      toggle.setAttribute('role','switch'); toggle.setAttribute('aria-checked',String(task.enabled)); toggle.setAttribute('aria-label',`Activar ${task.name}`);
      header.append(element('h4',task.name),toggle); card.append(header);
      const strip=element('div',undefined,'task-strip');
      const panel=(label,part,aria)=>{ const node=button('',()=>openEditor(task,part)); node.className='task-panel'; node.setAttribute('aria-label',aria); node.append(element('span',label,'task-panel-label')); strip.append(node); return node; };
      const when=panel('Cuándo','when','Cambiar cuándo'), whenBody=element('div',undefined,'task-panel-body'), whenText=element('span',ScheduleTime.describe(task.cron));
      if (task.enabled) whenText.append(element('small',ScheduleTime.nextText(task.next_run_at?.unix,Date.now())));
      whenBody.append(icon(icons.clock),whenText); when.append(whenBody);
      const what=panel('Qué hace','what','Cambiar qué hace'), whatBody=element('div',undefined,'task-panel-body'), instruction=element('span',task.instruction || '','task-instruction');
      instruction.setAttribute('title',task.instruction || ''); whatBody.append(icon(icons.note),instruction); what.append(whatBody);
      const where=panel('Te avisa en','where','Cambiar dónde te avisa'), destinations=element('div',undefined,'task-destinations');
      const addDestination=(label,path)=>{ const chip=element('span',undefined,'task-destination'); chip.append(icon(path),element('span',label)); destinations.append(chip); };
      if (task.deliver?.conversation) addDestination('Conversación',icons.chat);
      if (task.deliver?.ntfy) addDestination('Aviso en el móvil',icons.phone);
      const delivery=task.deliver || {}, targets=delivery.voice_targets?.length ? delivery.voice_targets : (delivery.voice_devices || (delivery.voice_device ? [delivery.voice_device] : [])).map(id=>({device:id}));
      for (const target of targets) { const id=target.device ?? target.group, name=target.device===controlId ? 'Este dispositivo' : (target.device!==undefined ? voiceData?.devices : voiceData?.groups)?.find(item=>item.id===id)?.name || id; addDestination(name,icons.device); }
      if (!destinations.children.length) addDestination('Solo queda guardado',icons.note);
      where.append(destinations);
      if (active?.id===task.id) { card.append(active.editor.element); }
      else card.append(strip);
      const foot=element('div',undefined,'task-foot'), speech=element('div',undefined,'task-speech');
      const worried=task.last_run?.status==='error';
      const face=icon(worried ? 'M12 1a11 11 0 1 0 0 22 11 11 0 0 0 0-22zM6 9l3 1m6 0 3-1M8 18q4-4 8 0' : 'M12 1a11 11 0 1 0 0 22 11 11 0 0 0 0-22zM6 10h3m6 0h3M8 15q4 4 8 0','task-face');
      const bubble=element('p',undefined,`task-bubble${worried ? ' is-error' : ''}`); bubble.append(stateLine(task.last_run));
      if (task.last_run && (task.last_run.finished_at || task.last_run.started_at)) bubble.append(element('small',ScheduleTime.agoText(task.last_run.finished_at || task.last_run.started_at,Date.now())));
      speech.append(face,bubble); foot.append(speech);
      const history=button('Ver historial',()=>{ if (selected===task.id) { selected=null; detailRevision++; render(); } else void openTask(task.id); });
      history.className='task-history'; history.setAttribute('aria-expanded',String(selected===task.id)); foot.append(history);
      const running=task.last_run?.status==='running' || pendingRuns.has(task.id);
      const run=button(running ? 'Ejecutando…' : 'Ejecutar ahora',async()=>{ pendingRuns.add(task.id); render(); await action(()=>transport.runNow(task.id)); pendingRuns.delete(task.id); render(); });
      run.disabled=running; run.className='comic-button task-run'; foot.append(run);
      const edit=button('Editar todo',()=>openEditor(task,null)); edit.className='comic-button task-edit'; foot.append(edit);
      if (!active || active.id!==task.id || active.part) card.append(foot);
      card._openers={when,what,where,all:edit}; card._taskId=task.id;
      if (selected===task.id) {
        const historyList=element('div',undefined,'task-runs');
        if (loadingRuns) historyList.append(element('p','Cargando ejecuciones…'));
        else if (!runs.length && !status.textContent) historyList.append(element('p','Todavía no hay ejecuciones.'));
        for (const entry of runs.slice(0,20)) {
          const row=element('div',undefined,`task-run-row${entry.id===targetRun ? ' is-target' : ''}`); row.append(stateLine(entry));
          if (entry.finished_at || entry.started_at) row.append(element('small',ScheduleTime.agoText(entry.finished_at || entry.started_at,Date.now())));
          if (entry.output) {
            const result=button('Ver resultado',()=>{ if (expandedRuns.has(entry.id)) expandedRuns.delete(entry.id); else expandedRuns.add(entry.id); render(); });
            result.setAttribute('aria-expanded',String(expandedRuns.has(entry.id))); row.append(result);
            if (expandedRuns.has(entry.id)) row.append(element('pre',entry.output));
          }
          historyList.append(row);
        }
        card.append(historyList);
      }
      return card;
    }
    function render() {
      const focused=active?.editor.element.contains?.(doc.activeElement) ? doc.activeElement : null;
      const selection=focused && typeof focused.selectionStart==='number' ? [focused.selectionStart,focused.selectionEnd] : null;
      items.hidden=false; items.replaceChildren();
      if (selected && !tasks.some(value=>value.id===selected)) { selected=null; detailRevision++; }
      back.hidden=true; title.textContent='Tareas';
      const create=button('+ Nueva tarea',()=>openEditor(null,null)); create.className='comic-button task-new'; items.append(create);
      if (active?.id===null) { if (!active.card) active.card=taskCard({id:null,name:'Nueva tarea',enabled:true,cron:'*/30 * * * *',deliver:{}}); items.append(active.card); }
      if (!tasks.length && !active) items.append(element('p','Todavía no tienes tareas programadas.'));
      for (const task of tasks) { if (active?.id===task.id) { if (!active.card) active.card=taskCard(task); items.append(active.card); } else items.append(taskCard(task)); }
      if (active && active.id!==null && !tasks.some(t=>t.id===active.id)) items.append(active.card);
      if (focused) { focused.focus(); if (selection) focused.setSelectionRange?.(...selection); }
    }
    function closeEditor() {
      if (!active) return;
      const previous=active; active=null; status.textContent=''; render();
      const card=previous.isNew ? null : items.children && [...items.children].find(node=>node._taskId===previous.id);
      (card?._openers?.[previous.part || 'all'] || items.children[0])?.focus?.();
    }
    function openEditor(task, part) {
      if (active && active.editor.isDirty() && !confirmDelete('Hay cambios sin guardar. ¿Descartarlos?')) return;
      active=null;
      const multiple=!!voiceData || typeof transport.voiceTargets==='function';
      const targets=voiceData ? voiceTargets() : multiple ? transport.voiceTargets() : [{id:controlId,name:'Este dispositivo',online:true,this_device:true}];
      const state={id:task?.id ?? null,isNew:!task,part,card:null,editor:null}; active=state; status.textContent='';
      state.editor=TaskEditor.create({doc,task,parts:part?[part]:['when','what','where'],targets,multiple,typed:!!voiceData,showUnknown:multiple,groups:groupsView?.element,
        onCancel:()=>closeEditor(),
        onSave:async value=>{
          const voices=value.deliver.voice_devices || [];
          const deliver=value.deliver.voice_targets || multiple ? value.deliver : {conversation:value.deliver.conversation,ntfy:value.deliver.ntfy,voice_device:voices[0] || null};
          const payload={...(state.id!==null ? {id:state.id} : {}),...value,deliver};
          state.editor.setBusy(true); const before=revision, result=await action(()=>transport.upsert(payload)); state.editor.setBusy(false);
          if (!result) { state.editor.setError(status.textContent); return; }
          if (before===revision && result.task) tasks=[...tasks.filter(t=>t.id!==result.task.id),result.task];
          if (active===state) { if (state.id===null && result.task) state.id=result.task.id; closeEditor(); }
        },
        onDelete:task ? async()=>{
          if (!confirmDelete('¿Borrar esta tarea programada?')) return;
          state.editor.setBusy(true); const before=revision, result=await action(()=>transport.delete(state.id)); state.editor.setBusy(false);
          if (!result) { state.editor.setError(status.textContent); return; }
          if (before===revision) tasks=tasks.filter(t=>t.id!==state.id);
          if (active===state) closeEditor();
        } : null
      });
      render(); state.editor.focus();
    }
    async function openTask(id, run=null) {
      targetRun=run; expandedRuns.clear(); if (run) expandedRuns.add(run); selected=id; runs=[]; loadingRuns=true; const request=++detailRevision; status.textContent=''; render();
      const result=await action(()=>transport.runs(id,20));
      if (request !== detailRevision || selected !== id) return;
      loadingRuns=false;
      if (result) runs=Array.isArray(result.runs) ? result.runs : [];
      render();
      if (run) items.children[[...tasks].findIndex(task=>task.id===id)+1]?.scrollIntoView?.({block:'nearest'});
    }
    async function open() {
      if (typeof window !== 'undefined' && window.settingsView) await window.settingsView.openTab('schedules');
      dialog.hidden=false; selected=null; targetRun=null; const request=++detailRevision; status.textContent=''; render();
      const before=revision;
      const loadingVoice=loadVoiceData();
      const result=await action(()=>transport.list());
      await loadingVoice;
      if (result && request===detailRevision && !dialog.hidden) {
        controlId=typeof result.control_id==='string' ? result.control_id : null;
        if (voiceData) active?.editor.setTargets(voiceTargets());
        if (before===revision) { tasks=Array.isArray(result.tasks) ? result.tasks : []; render(); }
      }
      return !!result && request===detailRevision && !dialog.hidden;
    }
    async function openRun(id) {
      if (!await open()) return;
      const request=++detailRevision;
      status.textContent='Buscando ejecución…';
      let failed=false;
      for (const task of tasks) {
        if (request!==detailRevision || dialog.hidden) return;
        let result;
        try { result=check(await transport.runs(task.id,100)); }
        catch (error) { failed=true; continue; }
        if (request!==detailRevision || dialog.hidden) return;
        const found=(result.runs || []).find(run=>run.id===id);
        if (found) {
          selected=task.id; targetRun=id; expandedRuns.clear(); expandedRuns.add(id); runs=[found]; loadingRuns=false; status.textContent=''; render();
          items.children[tasks.findIndex(value=>value.id===task.id)+1]?.scrollIntoView?.({block:'nearest'}); return;
        }
      }
      if (request===detailRevision && !dialog.hidden) status.textContent=failed ? 'No se pudo buscar la ejecución en todas las tareas.' : 'No se encontró la ejecución entre las últimas 100 de cada tarea.';
    }
    const openButton=el('schedules-open'), closeButton=el('schedules-close');
    if (openButton) openButton.addEventListener('click',()=>{ void open(); });
    if (closeButton) closeButton.addEventListener('click',()=>{ dialog.hidden=true; detailRevision++; });
    back.addEventListener('click',()=>{ if (active) closeEditor(); else { selected=null; detailRevision++; status.textContent=''; render(); } });
    if (typeof window !== 'undefined' && window.TimeZone) window.TimeZone.subscribe(() => { if (!active) render(); });
    await listen('voice-targets-changed',event=>{ if (!applyVoiceData(event?.payload)) void loadVoiceData(); });
    await listen('schedule-changed',event=>{
      if (!Array.isArray(event.payload)) return;
      revision++; tasks=event.payload; render();
    });
    return {open, openTask, openRun};
  }
  return {client, mount, presetToCron, cronToPreset};
});
