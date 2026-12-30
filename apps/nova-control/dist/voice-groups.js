(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.VoiceGroups = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function create({doc, load, put, remove, onChange}) {
    const element = doc.createElement('section'); element.className = 'voice-groups';
    const elements = {div:()=>doc.createElement('div'), p:()=>doc.createElement('p'), span:()=>doc.createElement('span'), strong:()=>doc.createElement('strong'), small:()=>doc.createElement('small'), label:()=>doc.createElement('label'), input:()=>doc.createElement('input'), button:()=>doc.createElement('button')};
    let data = {devices:[], groups:[]}, form = null, deleting = null, busy = false, error = '';
    function el(tag, cls, content) { const n=elements[tag](); if (tag === 'input') { for (const [name,value] of Object.entries({autocomplete:'off',autocorrect:'off',autocapitalize:'off',spellcheck:'false'})) n.setAttribute(name,value); } if (cls) n.className=cls; if (content !== undefined) n.textContent=content; return n; }
    function action(label, handler, cls) { const b=el('button',cls,label); b.type='button'; b.disabled=busy; b.addEventListener('click',()=>{ if (!busy) handler(); }); return b; }
    function setData(next) { data=next || {devices:[],groups:[]}; render(); }
    async function refresh(next) { if (next !== undefined) { setData(next); return next; } const result=await load(); setData(result); return result; }
    async function write(fn) {
      if (busy) return;
      busy=true; error=''; render();
      let next;
      try { next=await fn(); }
      catch (e) { busy=false; error=e && e.message ? e.message : String(e); render(); return; }
      data=next; form=null; deleting=null; busy=false; render(); if (onChange) onChange(next);
    }
    function save() {
      if (busy || !form) return;
      const name=form.name.trim();
      const devices=data.devices.filter(d=>form.selected.has(d.id)).map(d=>d.id);
      if (!name) { error='Escribe un nombre'; render(); return; }
      if (!devices.length) { error='Elige al menos un dispositivo'; render(); return; }
      const payload={name,devices}; if (form.id != null) payload.id=form.id;
      write(()=>put(payload));
    }
    function cancel() { if (busy) return; form=null; deleting=null; error=''; render(); }
    function keys(e) { if (!form || busy) return; if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); cancel(); } else if (e.key === 'Enter') { e.preventDefault(); e.stopPropagation(); save(); } }
    element.addEventListener('keydown',keys);
    function render(focusCancel, focusDevice) {
      element.replaceChildren(); let cancelFocus = null, rowFocus = null;
      if (form) {
        const label=el('label','voice-groups-field'); label.append(el('span',null,'Nombre del grupo'));
        const input=el('input'); input.type='text'; input.value=form.name; input.setAttribute('maxlength','40'); input.setAttribute('aria-label','Nombre del grupo'); input.disabled=busy;
        input.addEventListener('input',()=>{ form.name=input.value; }); input.addEventListener('keydown',keys); label.append(input); element.append(label);
        const rows=el('div','voice-groups-rows'); element.append(rows);
        const missing=[...form.selected].filter(id=>!data.devices.some(d=>d.id===id));
        for (const device of [...data.devices,...missing.map(id=>({id,name:id,missing:true}))]) {
          const checked=form.selected.has(device.id);
          const row=action('',()=>{ if (checked) form.selected.delete(device.id); else form.selected.add(device.id); render(false,device.id); },'voice-groups-row');
          row.setAttribute('role','checkbox'); row.setAttribute('aria-checked',String(checked));
          const tick=el('span','voice-groups-check',checked ? '✓' : ''); tick.setAttribute('aria-hidden','true'); row.append(tick);
          const copy=el('span','voice-groups-copy'); copy.append(el('strong',null,device.name));
          if (device.missing || !device.online) copy.append(el('small','voice-groups-muted',device.missing ? 'ya no existe' : 'sin conexión'));
          row.append(copy); rows.append(row); if (device.id === focusDevice) rowFocus=row;
        }
        const actions=el('div','voice-groups-actions'); actions.append(action('Guardar grupo',save,'voice-groups-save'),action('Cancelar',cancel)); element.append(actions);
      } else {
        if (!data.groups.length) element.append(el('p',null,'Todavía no hay grupos.'));
        for (const group of data.groups) {
          const item=el('div','voice-groups-item'); item.append(el('strong',null,group.name));
          item.append(el('span',null,group.devices.map(id=>{ const device=data.devices.find(d=>d.id===id); return device ? device.name : id; }).join(', ')));
          const actions=el('div','voice-groups-actions'); actions.append(action('Editar',()=>{ form={id:group.id,name:group.name,selected:new Set(group.devices)}; deleting=null; error=''; render(); },''),action('Borrar',()=>{ deleting=group.id; error=''; render(true); },'')); item.append(actions);
          if (deleting === group.id) { item.append(el('p',null,'¿Borrar este grupo? Se quitará de las tareas que lo usan.')); const confirm=el('div','voice-groups-actions'); const no=action('Cancelar',cancel); confirm.append(action('Borrar',()=>write(()=>remove(group.id))),no); item.append(confirm); if (focusCancel) cancelFocus=no; }
          element.append(item);
        }
        element.append(action('Nuevo grupo',()=>{ form={name:'',selected:new Set()}; deleting=null; error=''; render(); },'voice-groups-new'));
      }
      if (error) { const alert=el('p','voice-groups-error',error); alert.setAttribute('role','alert'); element.append(alert); }
      if (cancelFocus) cancelFocus.focus(); else if (rowFocus) rowFocus.focus();
    }
    render();
    return {element,refresh,setData};
  }
  return {create};
});
