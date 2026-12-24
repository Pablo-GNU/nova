(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.Secrets = api;
    const {invoke} = root.__TAURI__.core, {listen} = root.__TAURI__.event;
    root.secretsView = api.mount(document, api.client(invoke), listen);
    root.secretsView.catch(() => console.warn('No se pudo iniciar Secretos'));
  }
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function client(invoke) {
    return {list: () => invoke('secret_list'), upsert: args => invoke('secret_upsert', args), delete: name => invoke('secret_delete', {name})};
  }
  async function mount(doc, transport, listen, options = {}) {
    const field = id => doc.getElementById('secret-' + id);
    const items=field('items'), status=field('status'), form=field('form');
    const confirmDelete=options.confirm || (message => window.confirm(message));
    let secrets=[], editing=false, editName=null, revision=0, formRevision=0, supported=true, active=false;
    let openedDestinations=null, conflict=false, pendingConflict=false, savingForm=null, statusKind='';
    const pendingFailures=[];
    const conflictMessage='Este secreto ha cambiado en otro dispositivo. Cancela y vuelve a abrirlo.';
    const setStatus=(message,kind='')=>{ status.textContent=message; statusKind=kind; };
    const sameDestinations=(a,b)=>a.length===b.length && [...a].sort().every((value,index)=>value===[...b].sort()[index]);
    const element=(tag,text,className) => { const node=({button:()=>doc.createElement('button'),section:()=>doc.createElement('section'),strong:()=>doc.createElement('strong'),p:()=>doc.createElement('p')})[tag](); if (text !== undefined) node.textContent=text; if (className) node.className=className; return node; };
    const button=(label,fn) => { const node=element('button',label,'comic-button'); node.type='button'; node.addEventListener('click',fn); return node; };
    function closeForm() { formRevision++; field('save').disabled=false; field('value').value=''; editing=false; render(); }
    function close() { active=false; closeForm(); }
    function openForm(secret) {
      formRevision++; field('save').disabled=false; conflict=false; pendingConflict=false;
      openedDestinations=secret ? [...secret.destinations] : null;
      editing=true; editName=secret ? secret.name : null; setStatus(''); items.hidden=true; form.hidden=false;
      field('name').value=secret ? secret.name : ''; field('name').readOnly=!!secret;
      field('value').value=''; field('value-hint').textContent=secret ? 'Guardado — deja el valor vacío para mantener el actual.' : '';
      field('destinations').value=secret ? secret.destinations.join('\n') : '';
    }
    function render() {
      if (!supported) { if (editing) formRevision++; field('save').disabled=false; field('value').value=''; editing=false; form.hidden=true; items.hidden=true; setStatus('Actualiza core para usar los secretos','unsupported'); return; }
      if (editing) return;
      form.hidden=true; items.hidden=false; items.replaceChildren();
      if (active && pendingFailures.length) setStatus(pendingFailures.splice(0).join(' '),'late');
      items.append(element('p','Nova usa un secreto por su nombre y nunca ve su valor.','conversation-caption'),button('Añadir secreto',()=>openForm(null)));
      if (!secrets.length) items.append(element('p','Un secreto permite usar una clave sin compartir su valor con Nova.'));
      for (const secret of secrets) {
        const card=element('section',undefined,'schedule-card');
        card.append(element('strong',secret.name),element('p','Destinos aprobados: '+(secret.destinations.join(', ') || 'Ninguno')),element('p','Servidores: '+(secret.used_by.join(', ') || 'Ninguno')),element('p',secret.last_used_at == null ? 'Nunca usado' : 'Último uso: '+new Date(secret.last_used_at*1000).toLocaleString()));
        card.append(button('Editar',()=>openForm(secret)),button('Eliminar',async()=>{
          if (!confirmDelete(`¿Eliminar el secreto ${secret.name}? Nova dejará de poder usarlo.`)) return;
          setStatus(''); const before=revision;
          try { const result=await transport.delete(secret.name); if (!result?.ok) throw new Error(result?.error?.message || 'No se pudo completar la operación.'); if (before===revision) { secrets=secrets.filter(item=>item.name!==secret.name); render(); } }
          catch (error) { setStatus(error?.message || String(error),'delete'); }
        })); items.append(card);
      }
    }
    field('name').addEventListener('input',()=>{ field('name').value=field('name').value.toUpperCase(); });
    field('cancel').addEventListener('click',()=>{ setStatus(''); closeForm(); });
    form.addEventListener('submit',async event=>{
      event.preventDefault();
      if (conflict) { setStatus(conflictMessage,'conflict'); return; }
      const name=field('name').value.trim(), destinations=field('destinations').value.split(/\r?\n/).map(line=>line.trim()).filter(Boolean);
      if (!/^[A-Z][A-Z0-9_]{0,63}$/.test(name) || destinations.length>16 || (!editName && !field('value').value)) { setStatus('Revisa el nombre, el valor y los destinos (máximo 16).'); return; }
      if (field('save').disabled) return;
      let value=field('value').value || null;
      const hadValue=value!==null, currentForm=formRevision, before=revision;
      setStatus(''); field('save').disabled=true; savingForm=currentForm;
      let rejected=false;
      try {
        let promise;
        try { promise=transport.upsert({create:!editName,name,value,destinations}); }
        finally { field('value').value=''; }
        let result;
        try { result=await promise; } catch (error) { rejected=true; throw error; }
        if (!result?.ok) throw new Error(result?.error?.message || 'No se pudo guardar.');
        if (before===revision && result.secret) secrets=[...secrets.filter(item=>item.name!==result.secret.name),result.secret].sort((a,b)=>a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
        if (currentForm===formRevision) { editing=false; setStatus(`Guardado. Úsalo como \${secret:${name}}`,'save'); render(); }
        else if (!editing) render();
      } catch (error) {
        let message=error?.message || String(error);
        if (value && message.includes(value)) message='No se pudo guardar.';
        else if (rejected && (message==='offline' || message==='request timed out')) message='No se sabe si se guardó. Comprueba la lista antes de repetirlo.';
        const unknown=message==='No se sabe si se guardó. Comprueba la lista antes de repetirlo.';
        if (currentForm===formRevision) {
          if (pendingConflict) conflict=true;
          if (conflict && !unknown) { setStatus(conflictMessage,'conflict'); }
          else {
            if (hadValue && !unknown && !/[.!?]$/.test(message)) message+='.';
            setStatus(message+(hadValue && !unknown ? ' Escribe el valor de nuevo.' : ''),'save');
          }
        } else { pendingFailures.push(`No se pudo guardar ${name}: ${message}`); if (!editing) render(); }
      } finally { value=null; if (savingForm===currentForm) savingForm=null; if (currentForm===formRevision) field('save').disabled=false; }
    });
    async function open() {
      active=true; const hasPending=pendingFailures.length>0; closeForm(); if (!supported) return; if (!hasPending) setStatus(''); const before=revision;
      try { const result=await transport.list(); if (!result?.ok) throw new Error(result?.error?.message || 'No se pudieron cargar los secretos.'); if (before===revision) { supported=true; secrets=Array.isArray(result.secrets) ? result.secrets : []; if (statusKind==='load') setStatus(''); render(); } }
      catch (error) { if (before===revision && statusKind!=='late') setStatus(error?.message || String(error),'load'); }
    }
    await listen('secrets-changed',event=>{
      const payload=event.payload; if (!payload || typeof payload.supported!=='boolean' || (payload.supported && !Array.isArray(payload.secrets))) return;
      revision++; if (payload.supported && (statusKind==='load' || statusKind==='unsupported')) setStatus('');
      if (payload.supported && editing && editName && Array.isArray(payload.secrets)) {
        const updated=payload.secrets.find(secret=>secret.name===editName);
        if (!updated || !sameDestinations(openedDestinations,updated.destinations)) {
          if (savingForm===formRevision) pendingConflict=true;
          else { conflict=true; setStatus(conflictMessage,'conflict'); }
        }
      }
      supported=payload.supported; secrets=Array.isArray(payload.secrets) ? payload.secrets : []; render();
    });
    return {open,close};
  }
  return {client,mount};
});
