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
  function client(invoke) {
    return {
      list: () => invoke('schedule_list'),
      upsert: task => invoke('schedule_upsert', {task}),
      delete: id => invoke('schedule_delete', {id}),
      enable: (id, enabled) => invoke('schedule_enable', {id, enabled}),
      runNow: id => invoke('schedule_run_now', {id}),
      runs: (id, limit) => invoke('schedule_runs', {id, limit})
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
    let tasks=[], selected=null, runs=[], loadingRuns=false, revision=0, detailRevision=0, editing=false, editId=null, controlId=null, targetRun=null;
    const form=el('schedule-form'), field=id=>el('schedule-'+id);
    const confirmDelete=options.confirm || (message=>window.confirm(message));
    const element = (tag, text, className) => {
      const node=({button:()=>doc.createElement('button'), span:()=>doc.createElement('span'), p:()=>doc.createElement('p'), section:()=>doc.createElement('section'), details:()=>doc.createElement('details'), summary:()=>doc.createElement('summary'), pre:()=>doc.createElement('pre'), option:()=>doc.createElement('option')})[tag]();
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
      return new Date(value * 1000).toLocaleString('es-ES', {timeZone:'Europe/Madrid'});
    }
    function chip(run) {
      const labels={ok:'Completada',error:'Error',running:'En curso',skipped:'Omitida'};
      return element('span',`${labels[run.status] || run.status}${run.delayed ? ' · con retraso' : ''}`,'schedule-chip');
    }
    async function action(fn) {
      try { status.textContent=''; return check(await fn()); }
      catch (error) { status.textContent=error?.message || String(error); return null; }
    }
    function render() {
      if (editing) return;
      form.hidden=true; items.hidden=false;
      items.replaceChildren();
      const task=tasks.find(value=>value.id===selected);
      if (selected && !task) { selected=null; detailRevision++; }
      back.hidden=!selected;
      title.textContent=task ? task.name : 'Tareas';
      if (task) {
        items.append(button('Editar',()=>openForm(task)));
        if (loadingRuns) items.append(element('p','Cargando ejecuciones…'));
        else if (!runs.length && !status.textContent) items.append(element('p','Todavía no hay ejecuciones.'));
        for (const run of runs.filter(run=>!targetRun || run.id===targetRun)) {
          const card=element('section',undefined,'schedule-card');
          card.append(chip(run), element('p',`Inicio: ${time(run.started_at)}`));
          if (run.error) card.append(element('p',`Error o notas: ${run.error}`));
          if (run.output) {
            const details=element('details'), summary=element('summary','Ver resultado'), output=element('pre',run.output);
            if (targetRun === run.id) details.open=true;
            details.append(summary,output); card.append(details);
          }
          items.append(card);
        }
        return;
      }
      items.append(button('Nueva tarea',()=>openForm(null)));
      if (!tasks.length) items.append(element('p','Todavía no tienes tareas programadas.'));
      for (const task of tasks) {
        const card=element('section',undefined,'schedule-card');
        card.append(button(task.name,()=>{ void openTask(task.id); }),element('p',task.describe_es || ''));
        card.append(element('p',`Próxima ejecución: ${task.next_run_at?.madrid || 'Sin programar'}`));
        if (task.last_run) card.append(element('p','Última ejecución:'),chip(task.last_run));
        else card.append(element('p','Todavía no se ha ejecutado.'));
        const toggle=button(task.enabled ? 'Activada' : 'Desactivada',async()=>{
          const desired=!task.enabled, before=revision; toggle.disabled=true;
          const result=await action(()=>transport.enable(task.id,desired));
          toggle.disabled=false;
          if (result && before===revision) {
            tasks=tasks.map(value=>value.id===task.id ? {...value,enabled:desired} : value);
            render();
          }
        });
        toggle.setAttribute('role','switch'); toggle.setAttribute('aria-checked',String(task.enabled));
        toggle.setAttribute('aria-label',`Activar ${task.name}`); card.append(toggle);
        const run=button('Ejecutar ahora',async()=>{
          run.disabled=true; await action(()=>transport.runNow(task.id)); run.disabled=false;
        });
        card.append(run); items.append(card);
      }
    }
    function updatePreset() {
      const kind=field('preset').value;
      field('time-row').hidden=kind==='advanced';
      field('day-row').hidden=kind!=='weekly';
      field('cron-row').hidden=kind!=='advanced';
    }
    function openForm(task) {
      editing=true; editId=task?.id || null; detailRevision++; status.textContent='';
      items.hidden=true; form.hidden=false; back.hidden=false;
      title.textContent=task ? 'Editar tarea' : 'Nueva tarea';
      field('name').value=task?.name || ''; field('instruction').value=task?.instruction || '';
      const preset=task ? cronToPreset(task.cron) : {kind:'daily',time:'07:00'};
      field('preset').value=preset.kind; field('time').value=preset.time || '07:00';
      field('day').value=String(preset.day ?? 1); field('cron').value=preset.cron || '';
      field('ntfy').checked=!!task?.deliver?.ntfy; field('conversation').checked=!!task?.deliver?.conversation;
      const voice=task?.deliver?.voice_device || null; field('voice').checked=!!voice;
      const device=field('device'); device.replaceChildren();
      for (const id of [...new Set([controlId,voice].filter(Boolean))]) {
        const option=element('option',id===controlId ? 'Este dispositivo' : id); option.value=id; device.append(option);
      }
      device.value=voice || controlId || ''; device.disabled=!field('voice').checked;
      field('delete').hidden=!task; updatePreset();
    }
    field('preset').addEventListener('change',updatePreset);
    field('voice').addEventListener('change',()=>{ field('device').disabled=!field('voice').checked; });
    form.addEventListener('submit',async event=>{
      event.preventDefault();
      const name=field('name').value.trim(), instruction=field('instruction').value.trim();
      let cron;
      try {
        if (!name || !instruction) throw new Error('Escribe un nombre y una instrucción.');
        cron=presetToCron({kind:field('preset').value,time:field('time').value,day:Number(field('day').value),cron:field('cron').value});
        if (field('voice').checked && !field('device').value) throw new Error('No se pudo identificar el dispositivo de voz.');
      } catch (error) { status.textContent=error.message; return; }
      const task={...(editId ? {id:editId} : {}),name,instruction,cron,deliver:{ntfy:field('ntfy').checked,conversation:field('conversation').checked,voice_device:field('voice').checked ? field('device').value : null}};
      field('save').disabled=true; field('delete').disabled=true;
      const before=revision, result=await action(()=>transport.upsert(task));
      field('save').disabled=false; field('delete').disabled=false;
      if (!result) return;
      if (before===revision && result.task) tasks=[...tasks.filter(value=>value.id!==result.task.id),result.task];
      editing=false; selected=null; render();
    });
    field('delete').addEventListener('click',async()=>{
      if (!editId || !confirmDelete('¿Borrar esta tarea programada?')) return;
      const id=editId, before=revision; field('save').disabled=true; field('delete').disabled=true;
      const result=await action(()=>transport.delete(id));
      field('save').disabled=false; field('delete').disabled=false;
      if (!result) return;
      if (before===revision) tasks=tasks.filter(task=>task.id!==id);
      editing=false; selected=null; render();
    });
    async function openTask(id) {
      targetRun=null; selected=id; runs=[]; loadingRuns=true; const request=++detailRevision; status.textContent=''; render();
      const result=await action(()=>transport.runs(id,20));
      if (request !== detailRevision || selected !== id) return;
      loadingRuns=false;
      if (result) runs=Array.isArray(result.runs) ? result.runs : [];
      render();
    }
    async function open() {
      if (typeof window !== 'undefined' && window.settingsView) await window.settingsView.openTab('schedules');
      dialog.hidden=false; editing=false; selected=null; targetRun=null; const request=++detailRevision; status.textContent=''; render();
      const before=revision;
      const result=await action(()=>transport.list());
      if (result && request===detailRevision && !dialog.hidden) {
        controlId=typeof result.control_id==='string' ? result.control_id : null;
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
          selected=task.id; targetRun=id; runs=[found]; loadingRuns=false; status.textContent=''; render(); return;
        }
      }
      if (request===detailRevision && !dialog.hidden) status.textContent=failed ? 'No se pudo buscar la ejecución en todas las tareas.' : 'No se encontró la ejecución entre las últimas 100 de cada tarea.';
    }
    const openButton=el('schedules-open'), closeButton=el('schedules-close');
    if (openButton) openButton.addEventListener('click',()=>{ void open(); });
    if (closeButton) closeButton.addEventListener('click',()=>{ dialog.hidden=true; detailRevision++; });
    back.addEventListener('click',()=>{ if (editing) { editing=false; } else { selected=null; detailRevision++; } status.textContent=''; render(); });
    await listen('schedule-changed',event=>{
      if (!Array.isArray(event.payload)) return;
      revision++; tasks=event.payload; render();
    });
    return {open, openTask, openRun};
  }
  return {client, mount, presetToCron, cronToPreset};
});
