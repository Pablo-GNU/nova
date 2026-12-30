(function (root, factory) {
  const api = factory(typeof module === 'object' && module.exports ? require('./schedule-time.js') : root.ScheduleTime);
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.TaskEditor = api;
})(typeof window === 'undefined' ? null : window, function (ScheduleTime) {
  'use strict';
  function create({doc, task, parts = ['when','what','where'], targets = [], multiple = false, typed = false, showUnknown = true, groups = null, onSave, onCancel, onDelete}) {
    const base = task || {name:'', instruction:'', cron:'*/30 * * * *', deliver:{conversation:true, ntfy:false, voice_devices:[]}};
    const delivery = base.deliver || {};
    let voices = Array.isArray(delivery.voice_devices) ? [...delivery.voice_devices] : delivery.voice_device ? [delivery.voice_device] : [];
    let typedTargets = multiple && (typed || targets.some(t => t.kind === 'device' || t.kind === 'group'));
    let selectedTargets = Array.isArray(delivery.voice_targets) ? delivery.voice_targets.map(t => t.device !== undefined ? {kind:'device',id:t.device} : {kind:'group',id:t.group}) : voices.map(id => ({kind:'device',id}));
    let conversation = !!delivery.conversation, ntfy = !!delivery.ntfy, busy = false;
    const allParts = ['when','what','where'].every(p => parts.includes(p));
    const initial = ScheduleTime.parseCron(base.cron || '*/30 * * * *');
    let kind = initial.kind, every = initial.kind === 'every' ? initial.every : 30, unit = initial.kind === 'every' ? initial.unit : 'minutes';
    let time = initial.time || '09:00', days = initial.days ? [...initial.days] : [], cronText = initial.kind === 'cron' ? initial.cron : (base.cron || '*/30 * * * *');
    const element = doc.createElement('div'); element.className = 'task-editor';
    const grid = doc.createElement('div'); grid.className = 'task-editor-grid' + (parts.length === 1 ? ' task-editor-single' : ''); element.append(grid);
    const left = doc.createElement('div'), right = parts.length === 1 ? left : doc.createElement('div'); left.className = 'task-editor-column'; right.className = 'task-editor-column'; grid.append(left); if (right !== left) grid.append(right);
    const controls = [];
    function node(tag, cls, text) { const n = {div:()=>doc.createElement('div'), section:()=>doc.createElement('section'), label:()=>doc.createElement('label'), span:()=>doc.createElement('span'), strong:()=>doc.createElement('strong'), p:()=>doc.createElement('p'), button:()=>doc.createElement('button')}[tag](); if (cls) n.className = cls; if (text !== undefined) n.textContent = text; return n; }
    function btn(label, handler) { const b = node('button','task-editor-button',label); b.type = 'button'; b.addEventListener('click', () => { if (!busy) handler(); }); controls.push(b); return b; }
    function field(parent, label, multiline, value) {
      const wrap = node('label','task-editor-field'); wrap.append(node('span',null,label));
      const input = multiline ? doc.createElement('textarea') : doc.createElement('input');
      if (!multiline) input.type = 'text';
      input.value = value || ''; input.setAttribute('aria-label',label);
      for (const [k,v] of Object.entries({autocomplete:'off',autocorrect:'off',autocapitalize:'off',spellcheck:'false'})) input.setAttribute(k,v);
      const error = node('span','task-editor-error'); error.setAttribute('role','alert');
      wrap.append(input,error); parent.append(wrap); controls.push(input); return {input,error};
    }
    let nameField, instructionField, timeField, cronField, preview, daysBox, intervalBox, radioBox, timeBox, cronBox, whereBox, voiceBox, note;
    if (parts.includes('what')) {
      if (allParts) nameField = field(left,'Nombre',false,base.name);
      instructionField = field(left,'Qué tiene que hacer',true,base.instruction);
    }
    function scheduleValue() { return kind === 'every' ? {kind,every,unit} : kind === 'cron' ? {kind,cron:cronText} : kind === 'days' ? {kind,time,days} : {kind,time}; }
    function updateSchedule() {
      if (!preview) return;
      intervalBox.hidden = kind !== 'every'; timeBox.hidden = kind !== 'daily' && kind !== 'days'; daysBox.hidden = kind !== 'days'; cronBox.hidden = kind !== 'cron';
      for (const b of radioBox.children) { const selected = b.mode === kind; b.setAttribute('aria-checked',String(selected)); b.tabIndex = selected ? 0 : -1; }
      for (const b of intervalBox.children) b.setAttribute('aria-pressed',String(b.amount === every && b.unit === unit));
      for (const b of daysBox.children) b.setAttribute('aria-pressed',String(days.includes(b.day)));
      try { preview.textContent = ScheduleTime.describe(ScheduleTime.toCron(scheduleValue())); } catch (e) { preview.textContent = e.message; }
    }
    if (parts.includes('when')) {
      const section = node('section','task-editor-section'); right.append(section); section.append(node('strong',null,'Cuándo'));
      radioBox = node('div','task-editor-segments'); radioBox.setAttribute('role','radiogroup'); radioBox.setAttribute('aria-label','Frecuencia'); section.append(radioBox);
      const modes = [['every','Cada rato'],['daily','Cada día'],['days','Días concretos'],['cron','Avanzado']];
      modes.forEach(([mode,label],i) => { const b = btn(label,()=>{kind=mode; updateSchedule();}); b.mode=mode; b.setAttribute('role','radio'); b.addEventListener('keydown',e=>{ if (!['ArrowLeft','ArrowRight','ArrowUp','ArrowDown'].includes(e.key) || busy) return; e.preventDefault(); const next=(i + (e.key === 'ArrowLeft' || e.key === 'ArrowUp' ? 3 : 1))%4; kind=modes[next][0]; updateSchedule(); radioBox.children[next].focus(); }); radioBox.append(b); });
      intervalBox=node('div','task-editor-choices'); section.append(intervalBox);
      for (const [values,u] of [[[5,10,15,20,30],'minutes'],[[1,2,3,4,6,8,12],'hours']]) for (const amount of values) { const b=btn(`${amount} ${u === 'minutes' ? 'min' : 'h'}`,()=>{every=amount;unit=u;updateSchedule();}); b.amount=amount; b.unit=u; intervalBox.append(b); }
      daysBox=node('div','task-editor-choices'); section.append(daysBox);
      ['Lunes','Martes','Miércoles','Jueves','Viernes','Sábado','Domingo'].forEach((label,i)=>{const b=btn(['L','M','X','J','V','S','D'][i],()=>{days=days.includes(i+1)?days.filter(d=>d!==i+1):[...days,i+1];updateSchedule();});b.day=i+1;b.setAttribute('aria-label',label);daysBox.append(b);});
      timeBox=node('div','task-editor-time'); section.append(timeBox); timeField=field(timeBox,'Hora',false,time);
      timeField.input.addEventListener('input',()=>{time=timeField.input.value;updateSchedule();});
      for (const [label,delta] of [['−',-15],['+',15]]) timeBox.append(btn(label,()=>{if (!/^(?:[01]\d|2[0-3]):[0-5]\d$/.test(time)) return; const [h,m]=time.split(':').map(Number); const n=(h*60+m+delta+1440)%1440; time=`${String(Math.floor(n/60)).padStart(2,'0')}:${String(n%60).padStart(2,'0')}`;timeField.input.value=time;updateSchedule();}));
      cronBox=node('div','task-editor-cron');section.append(cronBox);cronField=field(cronBox,'Horario (cron de cinco campos)',false,cronText);cronField.input.addEventListener('input',()=>{cronText=cronField.input.value;updateSchedule();});
      preview=node('p','task-editor-preview');preview.setAttribute('aria-live','polite');section.append(preview);updateSchedule();
    }
    function updateWhere(rowsOnly=false) {
      if (!rowsOnly) whereBox.replaceChildren();
      function toggle(label, checked, action, parent=whereBox, suffix='') { const b=btn('',()=>{action();updateWhere();}); b.className='task-editor-toggle'; b.setAttribute('role','checkbox'); b.setAttribute('aria-checked',String(checked)); const mark=node('span','task-editor-check',checked?'✓':'');mark.setAttribute('aria-hidden','true'); const copy=node('span','task-editor-copy',label); if (suffix) copy.append(node('span','task-editor-muted',suffix)); b.append(mark,copy);parent.append(b); }
      if (!rowsOnly) {
        toggle('Conversación',conversation,()=>{conversation=!conversation;});toggle('Aviso en el móvil',ntfy,()=>{ntfy=!ntfy;});whereBox.append(node('strong',null,'Leer en voz alta en'));
        voiceBox=node('div','task-editor-voice-rows'); whereBox.append(voiceBox);
      } else voiceBox.replaceChildren();
      if (typedTargets) {
        const has = t => selectedTargets.some(s => s.kind===t.kind && s.id===t.id);
        const rows=[...targets.filter(t=>t.kind==='group'),...targets.filter(t=>t.kind==='device'),...selectedTargets.filter(s=>!targets.some(t=>t.kind===s.kind && t.id===s.id)).map(s=>({...s,name:s.id,missing:true}))];
        rows.forEach(t=>{
          const group=t.kind==='device' && targets.find(g=>g.kind==='group' && has(g) && (g.devices || []).includes(t.id));
          const suffix=t.missing?' · ya no existe':t.kind==='group'?` · ${(t.devices || []).length} dispositivos`:group?` · incluido en ${group.name}`:t.this_device?' · este dispositivo':t.online===false?' · sin conexión':t.voice===false?' · voz desactivada':'';
          toggle(t.name,has(t) || !!group,()=>{selectedTargets=has(t)?selectedTargets.filter(s=>s.kind!==t.kind || s.id!==t.id):[...selectedTargets,{kind:t.kind,id:t.id}];},voiceBox,suffix);
          if (group) voiceBox.children[voiceBox.children.length-1].disabled=true;
        });
      } else {
        const rows=[...targets,...(showUnknown ? voices.filter(id=>!targets.some(t=>t.id===id)).map(id=>({id,name:id,online:true})) : [])];
        rows.forEach(t=>toggle(t.name,voices.includes(t.id),()=>{voices=voices.includes(t.id)?voices.filter(id=>id!==t.id):multiple?[...voices,t.id]:[t.id];},voiceBox,`${t.this_device?' · este dispositivo':''}${t.online === false?' · sin conexión':''}`));
      }
      if (groups && !rowsOnly) { const b=btn('Grupos…',()=>{groups.hidden=!groups.hidden; b.setAttribute('aria-expanded',String(!groups.hidden));}); b.setAttribute('aria-expanded',String(!groups.hidden)); whereBox.append(b,groups); }
      note.hidden=conversation || ntfy || (typedTargets ? selectedTargets.length : voices.length)>0;
    }
    if (parts.includes('where')) { const section=node('section','task-editor-section');right.append(section);section.append(node('strong',null,'Dónde'));whereBox=node('div','task-editor-targets');section.append(whereBox);note=node('p','task-editor-note','No te avisará; el resultado queda en el historial');section.append(note);updateWhere(); }
    const status=node('p','task-editor-error');status.setAttribute('role','alert');element.append(status);
    const snapshot=()=>JSON.stringify([nameField?.input.value,instructionField?.input.value,kind,every,unit,time,days,cronText,conversation,ntfy,voices,selectedTargets]);
    const initialSnapshot=snapshot();
    function save() {
      if (busy) return;
      let first=null, cron=base.cron;
      function validate(f, message) { if (!f) return; f.error.textContent=message; if (message && !first) first=f.input; }
      validate(nameField,nameField && !nameField.input.value.trim() ? 'Escribe un nombre' : '');
      validate(instructionField,instructionField && !instructionField.input.value.trim() ? 'Escribe qué tiene que hacer' : '');
      if (parts.includes('when')) { try { cron=ScheduleTime.toCron(scheduleValue()); validate(timeField,'');validate(cronField,''); } catch(e) { const f=kind==='cron'?cronField:timeField;validate(f,e.message); if (kind==='days' && !days.length) { preview.textContent=e.message; if (!first) first=daysBox.children[0]; } } }
      if (first) {first.focus();return;}
      const resultDelivery=typedTargets ? {conversation,ntfy,voice_targets:selectedTargets.map(t=>({[t.kind]:t.id}))} : {conversation,ntfy,voice_devices:[...voices]};
      if (onSave) onSave({name:nameField?nameField.input.value:base.name,instruction:instructionField?instructionField.input.value:base.instruction,cron,deliver:resultDelivery});
    }
    const actions=node('div','task-editor-actions');element.append(actions);const saveButton=btn('Guardar',save);saveButton.className+=' task-editor-save';actions.append(saveButton,btn('Cancelar',()=>{if(onCancel)onCancel();}));if(onDelete && allParts){const d=btn('Borrar tarea',onDelete);d.className+=' task-editor-delete';actions.append(d);}
    element.addEventListener('keydown',e=>{if(busy)return;if(e.key==='Escape'){e.preventDefault();e.stopPropagation?.();if(onCancel)onCancel();}else if(e.key==='Enter' && String(e.target.tagName).toLowerCase()==='input'){e.preventDefault();save();}});
    return {element,setTargets(next){ if (!typedTargets) selectedTargets=voices.map(id=>({kind:'device',id})); targets=next; multiple=true; typedTargets=true; if (whereBox) updateWhere(true); },isDirty(){return snapshot()!==initialSnapshot;},focus(){const target=nameField?.input || instructionField?.input || radioBox?.children[0] || whereBox?.children[0] || saveButton;target.focus();},setBusy(value){busy=!!value;controls.forEach(c=>{c.disabled=busy;});element.setAttribute('aria-busy',String(busy));},setError(text){status.textContent=text || '';}};
  }
  return {create};
});
