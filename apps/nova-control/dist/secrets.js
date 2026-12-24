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
    let secrets=[], editing=false, editName=null, revision=0, formRevision=0, supported=true;
    const element=(tag,text,className) => { const node=({button:()=>doc.createElement('button'),section:()=>doc.createElement('section'),strong:()=>doc.createElement('strong'),p:()=>doc.createElement('p')})[tag](); if (text !== undefined) node.textContent=text; if (className) node.className=className; return node; };
    const button=(label,fn) => { const node=element('button',label,'comic-button'); node.type='button'; node.addEventListener('click',fn); return node; };
    function close() { formRevision++; field('save').disabled=false; field('value').value=''; editing=false; render(); }
    function openForm(secret) {
      formRevision++; field('save').disabled=false;
      editing=true; editName=secret ? secret.name : null; status.textContent=''; items.hidden=true; form.hidden=false;
      field('name').value=secret ? secret.name : ''; field('name').readOnly=!!secret;
      field('value').value=''; field('value-hint').textContent=secret ? 'Guardado — deja el valor vacío para mantener el actual.' : '';
      field('destinations').value=secret ? secret.destinations.join('\n') : '';
    }
    function render() {
      if (!supported) { if (editing) formRevision++; field('save').disabled=false; field('value').value=''; editing=false; form.hidden=true; items.hidden=true; status.textContent='Actualiza core para usar los secretos'; return; }
      if (editing) return;
      form.hidden=true; items.hidden=false; items.replaceChildren();
      items.append(element('p','Nova usa un secreto por su nombre y nunca ve su valor.','conversation-caption'),button('Añadir secreto',()=>openForm(null)));
      if (!secrets.length) items.append(element('p','Un secreto permite usar una clave sin compartir su valor con Nova.'));
      for (const secret of secrets) {
        const card=element('section',undefined,'schedule-card');
        card.append(element('strong',secret.name),element('p','Destinos aprobados: '+(secret.destinations.join(', ') || 'Ninguno')),element('p','Servidores: '+(secret.used_by.join(', ') || 'Ninguno')),element('p',secret.last_used_at == null ? 'Nunca usado' : 'Último uso: '+new Date(secret.last_used_at*1000).toLocaleString()));
        card.append(button('Editar',()=>openForm(secret)),button('Eliminar',async()=>{
          if (!confirmDelete(`¿Eliminar el secreto ${secret.name}? Nova dejará de poder usarlo.`)) return;
          status.textContent=''; const before=revision;
          try { const result=await transport.delete(secret.name); if (!result?.ok) throw new Error(result?.error?.message || 'No se pudo completar la operación.'); if (before===revision) { secrets=secrets.filter(item=>item.name!==secret.name); render(); } }
          catch (error) { status.textContent=error?.message || String(error); }
        })); items.append(card);
      }
    }
    field('name').addEventListener('input',()=>{ field('name').value=field('name').value.toUpperCase(); });
    field('cancel').addEventListener('click',()=>{ status.textContent=''; close(); });
    form.addEventListener('submit',async event=>{
      event.preventDefault();
      const name=field('name').value.trim(), destinations=field('destinations').value.split(/\r?\n/).map(line=>line.trim()).filter(Boolean);
      if (!/^[A-Z][A-Z0-9_]{0,63}$/.test(name) || destinations.length>16 || (!editName && !field('value').value)) { status.textContent='Revisa el nombre, el valor y los destinos (máximo 16).'; return; }
      if (field('save').disabled) return;
      let value=field('value').value || null;
      const hadValue=value!==null, currentForm=formRevision, before=revision;
      status.textContent=''; field('save').disabled=true;
      try {
        let promise;
        try { promise=transport.upsert({create:!editName,name,value,destinations}); }
        finally { field('value').value=''; }
        const result=await promise;
        if (!result?.ok) throw new Error(result?.error?.message || 'No se pudo guardar.');
        if (before===revision && result.secret) secrets=[...secrets.filter(item=>item.name!==result.secret.name),result.secret].sort((a,b)=>a.name < b.name ? -1 : a.name > b.name ? 1 : 0);
        if (currentForm===formRevision) { editing=false; render(); status.textContent=`Guardado. Úsalo como \${secret:${name}}`; }
        else if (!editing) render();
      } catch (error) {
        if (currentForm===formRevision) {
          let message=error?.message || String(error);
          if (value && message.includes(value)) message='No se pudo guardar.';
          if (hadValue && !/[.!?]$/.test(message)) message+='.';
          status.textContent=message+(hadValue ? ' Escribe el valor de nuevo.' : '');
        }
      } finally { value=null; if (currentForm===formRevision) field('save').disabled=false; }
    });
    async function open() {
      close(); if (!supported) return; status.textContent=''; const before=revision;
      try { const result=await transport.list(); if (!result?.ok) throw new Error(result?.error?.message || 'No se pudieron cargar los secretos.'); if (before===revision) { supported=true; secrets=Array.isArray(result.secrets) ? result.secrets : []; render(); } }
      catch (error) { status.textContent=error?.message || String(error); }
    }
    await listen('secrets-changed',event=>{
      const payload=event.payload; if (!payload || typeof payload.supported!=='boolean') return;
      revision++; if (!supported && payload.supported) status.textContent='';
      supported=payload.supported; secrets=Array.isArray(payload.secrets) ? payload.secrets : []; render();
    });
    return {open,close};
  }
  return {client,mount};
});
