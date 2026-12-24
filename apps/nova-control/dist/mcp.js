(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.Mcp = api;
    const {invoke} = root.__TAURI__.core, {listen} = root.__TAURI__.event;
    root.mcpView = api.mount(document, api.client(invoke), listen);
    root.mcpView.catch(error => console.warn('No se pudo iniciar MCP', error));
  }
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function client(invoke) {
    return {
      list: () => invoke('mcp_list'),
      upsert: server => invoke('mcp_upsert', {server}),
      delete: id => invoke('mcp_delete', {id}),
      test: id => invoke('mcp_test', {id})
    };
  }
  async function mount(doc, transport, listen, options = {}) {
    const field = id => doc.getElementById('mcp-' + id);
    const items=field('items'), status=field('status'), form=field('form');
    const confirmDelete=options.confirm || (message => window.confirm(message));
    let servers=[], editing=false, editId=null, revision=0;
    const kind=(options.dropdown || window.ComicDropdown).create(field('kind'));
    for (const [value,label] of [['local','Local'],['remote','Remoto']]) { const option=doc.createElement('option'); option.value=value; option.textContent=label; kind.appendChild(option); }
    const element=(tag,text,className) => {
      const node=({button:()=>doc.createElement('button'),section:()=>doc.createElement('section'),strong:()=>doc.createElement('strong'),p:()=>doc.createElement('p'),span:()=>doc.createElement('span'),div:()=>doc.createElement('div'),option:()=>doc.createElement('option')})[tag](); if (text !== undefined) node.textContent=text;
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
    const input=(label,type='text') => { const node=field(type==='password' ? 'secret-template' : 'input-template').cloneNode(true); node.removeAttribute('id'); node.setAttribute('aria-label',label); return node; };
    function secretRow(container, secret={}) {
      const row=element('div',undefined,'mcp-row'), name=input('Nombre'), value=input('Valor','password');
      name.value=secret.name || ''; name.readOnly=!!secret.has_value;
      value.placeholder=secret.has_value ? 'Guardado — déjalo vacío para mantenerlo' : '';
      row.append(name,value,button('Quitar',()=>{ value.value=''; row.hidden=true; row.removed=true; }));
      if (Array.isArray(secret.refs) && secret.refs.length) row.append(element('p','Secretos: '+secret.refs.join(', '),'conversation-caption'));
      row.saved=!!secret.has_value; container.append(row);
    }
    function bindRow(bind={}) {
      const row=element('div',undefined,'mcp-row'), path=input('Ruta de carpeta'), wrap=element('div',undefined,'comic-dropdown'), trigger=button('',()=>{});
      trigger.setAttribute('aria-label','Acceso a la carpeta'); wrap.append(trigger);
      const access=(options.dropdown || window.ComicDropdown).create(trigger);
      for (const [value,label] of [['read','Solo lectura'],['write','Lectura y escritura']]) { const option=element('option',label); option.value=value; access.appendChild(option); }
      access.value=bind.writable ? 'write' : 'read'; path.value=bind.path || ''; row.access=access;
      row.append(path,wrap,button('Quitar',()=>{row.hidden=true;})); field('binds').append(row);
    }
    function clearSecrets() { for (const container of [field('env'),field('headers')]) for (const row of container.children) row.children[1].value=''; }
    function updateKind() { const local=kind.value==='local'; field('local').hidden=!local; field('remote').hidden=local; }
    function updateNetwork() { field('network-label').textContent=field('network').checked ? 'Con red' : 'Sin red'; }
    function openForm(server) {
      editing=true; editId=server?.id || null; status.textContent=''; items.hidden=true; form.hidden=false;
      field('name').value=server?.name || ''; field('description').value=server?.description || '';
      field('enabled').checked=server ? !!server.enabled : true; kind.value=server?.kind || 'local';
      field('command').value=server?.command || ''; field('args').value=(server?.args || []).join('\n'); field('url').value=server?.url || '';
      field('network').checked=server ? !!server.network : true;
      field('env').replaceChildren(); field('headers').replaceChildren(); field('binds').replaceChildren();
      for (const secret of server?.env || []) secretRow(field('env'),secret);
      for (const secret of server?.headers || []) secretRow(field('headers'),secret);
      for (const bind of server?.binds || []) bindRow(bind);
      updateKind(); updateNetwork();
    }
    kind.addEventListener('change',updateKind);
    field('network').addEventListener('change',updateNetwork);
    field('add-env').addEventListener('click',()=>secretRow(field('env')));
    field('add-headers').addEventListener('click',()=>secretRow(field('headers')));
    field('add-bind').addEventListener('click',()=>bindRow());
    field('cancel').addEventListener('click',()=>{ clearSecrets(); editing=false; status.textContent=''; render(); });
    form.addEventListener('submit',async event=>{
      event.preventDefault();
      const changes=container=>{ const values=Object.create(null); for (const row of container.children) { const name=row.children[0].value.trim(), value=row.children[1].value; if (name && row.removed && row.saved) values[name]=''; else if (name && !row.removed && value) values[name]=value; } return values; };
      const local=kind.value==='local', server={...(editId ? {id:editId} : {}),name:field('name').value.trim(),kind:kind.value,description:field('description').value.trim(),enabled:field('enabled').checked,command:local ? field('command').value.trim() : null,args:local ? field('args').value.split(/\r?\n/).filter(line=>line.length) : [],url:local ? null : field('url').value.trim(),env:changes(field('env')),headers:changes(field('headers')),network:field('network').checked,binds:local ? Array.from(field('binds').children).filter(row=>!row.hidden).map(row=>({path:row.children[0].value.trim(),writable:row.access.value==='write'})) : []};
      clearSecrets(); field('save').disabled=true;
      const before=revision, result=await action(()=>{ try { return transport.upsert(server); } finally { for (const map of [server.env,server.headers]) for (const key of Object.keys(map)) delete map[key]; } });
      field('save').disabled=false;
      if (!result) return;
      if (before===revision && result.server) servers=[...servers.filter(item=>item.id!==result.server.id),result.server];
      editing=false; render();
    });
    function render() {
      if (editing) return;
      form.hidden=true; items.hidden=false; items.replaceChildren();
      items.append(button('Añadir servidor',()=>openForm(null)));
      if (!servers.length) items.append(element('p','Todavía no tienes servidores MCP.'));
      for (const server of servers) {
        const card=element('section',undefined,'schedule-card');
        card.append(element('strong',server.name),element('span',server.kind==='local' ? 'Local' : 'Remoto','schedule-chip'),element('span',server.enabled ? 'Activo' : 'Desactivado','schedule-chip'),element('p',server.description));
        card.append(button('Editar',()=>openForm(server)));
        card.append(button('Probar',async()=>{
          const result=await action(()=>transport.test(server.id));
          if (result) { const tools=Array.isArray(result.tools) ? result.tools : []; status.textContent=`Conectado: ${tools.length} herramientas${tools.length ? ' — ' + tools.map(tool=>tool.name).join(', ') : ''}`; }
        }));
        card.append(button('Eliminar',async()=>{
          if (!confirmDelete(`¿Eliminar el servidor ${server.name}? Nova dejará de poder usarlo.`)) return;
          const before=revision, result=await action(()=>transport.delete(server.id));
          if (result && before===revision) { servers=servers.filter(item=>item.id!==server.id); render(); }
        }));
        items.append(card);
      }
      items.append(element('p','Los cambios se aplican al terminar la respuesta en curso.','conversation-caption'));
    }
    async function open() {
      clearSecrets(); editing=false; status.textContent=''; render();
      const before=revision, result=await action(()=>transport.list());
      if (result && before===revision) { servers=Array.isArray(result.servers) ? result.servers : []; render(); }
    }
    await listen('mcp-changed',event=>{
      if (!Array.isArray(event.payload)) return;
      revision++; servers=event.payload; render();
    });
    return {open};
  }
  return {client,mount};
});
