(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.Email = api;
    const {invoke} = root.__TAURI__.core, {listen} = root.__TAURI__.event;
    root.emailView = api.mount(document, api.client(invoke), listen);
    root.emailView.catch(error => console.warn('No se pudo iniciar Correo', error));
  }
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function client(invoke) {
    return {
      list: () => invoke('email_accounts'),
      upsert: account => invoke('email_upsert', {account}),
      delete: id => invoke('email_delete', {id}),
      test: id => invoke('email_test', {id})
    };
  }
  async function mount(doc, transport, listen, options = {}) {
    const field = id => doc.getElementById('email-' + id);
    const items=field('items'), status=field('status'), form=field('form');
    const preset=(options.dropdown || window.ComicDropdown).create(field('preset'));
    for (const [value,label] of [['gmail','Gmail'],['other','Otro']]) { const option=doc.createElement('option'); option.value=value; option.textContent=label; preset.appendChild(option); }
    const confirmDelete=options.confirm || (message => window.confirm(message));
    let accounts=[], editing=false, editId=null, revision=0;
    const element=(tag,text,className) => {
      const node=({button:()=>doc.createElement('button'),section:()=>doc.createElement('section'),strong:()=>doc.createElement('strong'),p:()=>doc.createElement('p'),span:()=>doc.createElement('span')})[tag](); if (text !== undefined) node.textContent=text;
      if (className) node.className=className; return node;
    };
    const button=(label,fn) => { const node=element('button',label,'comic-button'); node.type='button'; node.addEventListener('click',fn); return node; };
    async function action(fn) {
      try {
        status.textContent=''; const result=await fn();
        if (!result || result.ok !== true) throw new Error(result?.error?.message || 'No se pudo completar la operación.');
        return result;
      } catch (error) { status.textContent=error?.message || String(error); return null; }
    }
    function render() {
      if (editing) return;
      form.hidden=true; items.hidden=false; items.replaceChildren();
      items.append(button('Añadir cuenta',()=>openForm(null)));
      if (!accounts.length) items.append(element('p','Todavía no tienes cuentas de correo.'));
      for (const account of accounts) {
        const card=element('section',undefined,'schedule-card');
        card.append(element('strong',account.name),element('p',account.address));
        for (const [key,label] of [['can_read','Leer'],['can_send','Enviar'],['can_reply','Responder'],['can_delete','Borrar']]) {
          if (account[key]) card.append(element('span',label,'schedule-chip'));
        }
        card.append(button('Editar',()=>openForm(account)));
        card.append(button('Probar conexión',async()=>{
          const result=await action(()=>transport.test(account.id));
          if (result) status.textContent=result.test === false ? 'No se pudo probar la conexión.' : 'Conexión correcta';
        }));
        card.append(button('Eliminar',async()=>{
          if (!confirmDelete(`¿Eliminar la cuenta ${account.name}? Nova dejará de poder usarla.`)) return;
          const before=revision, result=await action(()=>transport.delete(account.id));
          if (result && before===revision) { accounts=accounts.filter(item=>item.id!==account.id); render(); }
        }));
        items.append(card);
      }
      items.append(element('p','Solo Nova, desde el core, puede usar estas cuentas. Enviará, responderá o borrará solo cuando tú se lo pidas.','conversation-caption'));
    }
    function updatePreset() {
      const gmail=preset.value==='gmail';
      field('manual').hidden=gmail; field('gmail-help').hidden=!gmail;
      if (gmail) {
        field('imap-host').value='imap.gmail.com'; field('imap-port').value='993';
        field('smtp-host').value='smtp.gmail.com'; field('smtp-port').value='465';
        field('username').value=field('address').value.trim();
      }
    }
    function openForm(account) {
      editing=true; editId=account?.id || null; status.textContent=''; items.hidden=true; form.hidden=false;
      field('name').value=account?.name || ''; field('address').value=account?.address || '';
      const gmail=!account || (account.imap_host==='imap.gmail.com' && account.imap_port===993 && account.smtp_host==='smtp.gmail.com' && account.smtp_port===465 && account.username===account.address && account.imap_tls==='tls' && account.smtp_tls==='tls');
      preset.value=gmail ? 'gmail' : 'other';
      field('imap-host').value=account?.imap_host || ''; field('imap-port').value=String(account?.imap_port || '');
      field('smtp-host').value=account?.smtp_host || ''; field('smtp-port').value=String(account?.smtp_port || '');
      field('username').value=account?.username || ''; field('password').value='';
      field('password').placeholder=account?.has_password ? 'Guardada — déjala vacía para mantenerla' : '';
      field('read').checked=account ? !!account.can_read : true; field('send').checked=!!account?.can_send; field('reply').checked=!!account?.can_reply; field('delete').checked=!!account?.can_delete;
      updatePreset();
    }
    preset.addEventListener('change',updatePreset);
    field('address').addEventListener('input',()=>{ if (preset.value==='gmail') updatePreset(); });
    field('cancel').addEventListener('click',()=>{ field('password').value=''; editing=false; status.textContent=''; render(); });
    form.addEventListener('submit',async event=>{
      event.preventDefault();
      const account={...(editId ? {id:editId} : {}),name:field('name').value.trim(),address:field('address').value.trim(),imap_host:field('imap-host').value.trim(),imap_port:Number(field('imap-port').value),imap_tls:'tls',smtp_host:field('smtp-host').value.trim(),smtp_port:Number(field('smtp-port').value),smtp_tls:'tls',username:field('username').value.trim(),can_read:field('read').checked,can_send:field('send').checked,can_reply:field('reply').checked,can_delete:field('delete').checked};
      if (field('password').value) account.password=field('password').value;
      field('password').value='';
      field('save').disabled=true;
      const before=revision, result=await action(()=>{
        try { return transport.upsert(account); } finally { delete account.password; }
      });
      field('save').disabled=false;
      if (!result) return;
      if (before===revision && result.account) accounts=[...accounts.filter(item=>item.id!==result.account.id),result.account];
      editing=false; render();
    });
    async function open() {
      editing=false; field('password').value=''; status.textContent=''; render();
      const before=revision, result=await action(()=>transport.list());
      if (result && before===revision) { accounts=Array.isArray(result.accounts) ? result.accounts : []; render(); }
    }
    await listen('email-changed',event=>{
      if (!Array.isArray(event.payload)) return;
      revision++; accounts=event.payload; render();
    });
    return {open};
  }
  return {client,mount};
});
