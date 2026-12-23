(function (root, factory) {
  const api = factory(root ? root.fileKind : require('./file-kind.js'));
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.FilesPanel = api;
    root.filesView = api.mount(document, root.__TAURI__, root.ComicDropdown);
    root.filesView.catch(error => console.warn('No se pudieron iniciar los archivos', error));
  }
})(typeof window === 'undefined' ? null : window, function (fileKind) {
  'use strict';
  async function mount(doc, tauri, dropdown, options = {}) {
    const el = id => doc.getElementById('files-' + id);
    const {invoke} = tauri.core, {listen} = tauri.event;
    const destination = dropdown.create(el('destination'));
    let received = [], outgoing = [], targets = {nodes:[], controls:[]}, selectedPath = null, viewed = null, deleting = false;
    const storage = options.storage || (typeof window !== 'undefined' ? window.localStorage : null);
    const historyKey = 'nova-files-outgoing';
    let connectionState = '', refreshError = null, connectionRevision = 0;
    function readList(key) { try { const list=JSON.parse(storage?.getItem(key) || '[]'); return Array.isArray(list) ? list : []; } catch (_) { return []; } }
    function mergeOutgoing(list, isSnapshot = false) {
      const previous=readList(historyKey), images=readList('nova-sent-images').filter(x=>x && x.id && x.name).map(x=>({transfer_id:x.id,name:x.name,local_path:x.path,size:x.size,conversation:x.conversation,created_at:x.date,to:{kind:'core'},state:'delivered'}));
      const byId=new Map();
      for (const file of [...previous,...images]) {
        if (!file || !file.transfer_id) continue;
        const clean=Object.fromEntries(Object.entries(file).filter(([,value])=>value !== undefined && value !== null));
        byId.set(file.transfer_id,{...byId.get(file.transfer_id),...clean});
      }
      for (const file of list) {
        if (!file || !file.transfer_id) continue;
        const old=byId.get(file.transfer_id), clean=Object.fromEntries(Object.entries(file).filter(([,value])=>value !== undefined && value !== null));
        byId.set(file.transfer_id,{...old,...clean,created_at:clean.created_at || old?.created_at || Date.now()/1000});
      }
      const now=Date.now()/1000, liveIds=new Set(list.map(file=>file?.transfer_id));
      outgoing=[...byId.values()].filter(file=>{ const date=Number(file.created_at || file.date || 0); return !date || now-date <= 30*86400; }).map(file=>{
        const date=Number(file.created_at || file.date || 0);
        return isSnapshot && date && now-date >= 600 && !liveIds.has(file.transfer_id) && ['sending','pending'].includes(file.state) ? {...file,state:'interrupted'} : file;
      }).sort((a,b)=>(Number(b.created_at || b.date || 0)-Number(a.created_at || a.date || 0))).slice(0,200);
      try { storage?.setItem(historyKey,JSON.stringify(outgoing)); } catch (_) { /* storage is optional */ }
    }
    mergeOutgoing([]);
    const confirmDelete = options.confirm || (message => window.confirm(message));
    let revisionReceived = 0, revisionOutgoing = 0, requestReceived = 0, requestOutgoing = 0, sequence = 0, uploading = null;
    const item = (tag, text, cls) => { const node=({section:()=>doc.createElement('section'),strong:()=>doc.createElement('strong'),p:()=>doc.createElement('p'),span:()=>doc.createElement('span')})[tag](); node.textContent=text; if (cls) node.className=cls; return node; };
    function party(value) { return !value ? 'Desconocido' : value.kind === 'core' ? 'Nova' : value.id || 'Desconocido'; }
    function render() {
      el('received').replaceChildren();
      for (const file of received.filter(f=>!(f.from?.kind === 'core' && /\.vista-previa\.pdf$/i.test(f.name))).slice().sort((a,b)=>(b.received_at || b.mtime || 0)-(a.received_at || a.mtime || 0))) {
        const row=item('section','','files-card');
        const date=Number(file.received_at || file.mtime || 0);
        const open = item('strong',file.name,'files-file');
        row.setAttribute('role','button'); row.tabIndex=0;
        row.addEventListener('click',()=>openViewer(file));
        row.addEventListener('keydown',event=>{ if ((!event.target || event.target === row) && (event.key === 'Enter' || event.key === ' ')) { event.preventDefault(); openViewer(file); } });
        const kind=fileKind(file.name,file.mime), image=kind==='image';
        const visual=image ? doc.createElement('img') : doc.createElement('span'); visual.className='files-type files-type-'+kind; visual.setAttribute('data-kind',kind);
        if (image) { visual.src=tauri.core.convertFileSrc(file.path); visual.alt=''; } else { visual.textContent=({pdf:'PDF',word:'DOC',excel:'XLS',powerpoint:'PPT',other:'ARCH'})[kind]; visual.setAttribute('aria-hidden','true'); }
        row.append(open, item('p',`${Number(file.size || 0).toLocaleString('es-ES')} bytes · De: ${party(file.from)} · ${date ? new Date(date * 1000).toLocaleString('es-ES') : 'Sin fecha'}`), visual);
        el('received').append(row);
      }
      el('outgoing').replaceChildren();
      const matchesUpload=file=>uploading && file.state==='sending' && file.name===uploading.name && file.to?.kind===uploading.to.kind && (file.to?.id ?? null)===(uploading.to.id ?? null);
      const displayed=outgoing.slice();
      if (uploading && !displayed.some(matchesUpload)) displayed.unshift({name:uploading.name,to:uploading.to,state:'sending'});
      for (const file of displayed) {
        const row=item('section','','files-card');
        const labels={sending:`Enviando ${matchesUpload(file) ? uploading.percent : 0}%`,pending:'Pendiente',interrupted:'Interrumpido',delivered:'Entregado',failed:'Falló',expired:'Caducó'};
        row.append(item('strong',file.name || file.transfer_id),item('p',`Para: ${party(file.to)}`),item('span',labels[file.state] || file.state,'files-chip'));
        const details=[];
        if (file.size != null) details.push(`${Number(file.size).toLocaleString('es-ES')} bytes`);
        if (file.conversation) details.push(`Conversación: ${file.conversation}`);
        if (file.created_at || file.date) details.push(new Date(Number(file.created_at || file.date) * 1000).toLocaleString('es-ES'));
        if (details.length) row.append(item('p',details.join(' · ')));
        if (file.local_path && /\.(png|jpe?g|gif|webp)$/i.test(file.name || '')) { const image=doc.createElement('img'); image.src=tauri.core.convertFileSrc(file.local_path); image.alt=file.name; image.className='files-thumbnail'; image.addEventListener('load',()=>{ void invoke('attachment_preview',{path:file.local_path}).catch(()=>{}); }); image.addEventListener('error',()=>{ image.hidden=true; }); row.append(image); }
        if (file.path) row.append(item('p',file.path));
        if (file.error) row.append(item('p',file.error));
        el('outgoing').append(row);
      }
    }
    function previewFor(file) {
      const stem=file.name.replace(/\.[^.]*$/, '');
      const dir=path=>path.slice(0, Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\')) + 1);
      return received.find(other=>other.path !== file.path && dir(other.path) === dir(file.path) && other.from?.kind === 'core' && other.name === `${stem}.vista-previa.pdf`);
    }
    function openViewer(file) {
      if (deleting) return;
      void invoke('attachment_preview',{path:file.path}).catch(()=>{});
      viewed=file; el('viewer-title').textContent=file.name; el('viewer-status').textContent='';
      const content=el('viewer-content'); content.replaceChildren();
      const ext=(/\.([^.]+)$/.exec(file.name)?.[1] || '').toLowerCase();
      const office=['doc','docx','xls','xlsx','ppt','pptx','odt','ods','odp','rtf'].includes(ext);
      const preview=office ? previewFor(file) : null;
      const pdf=office ? preview : file;
      const genericMime = value => !value || value.toLowerCase().split(';')[0].trim() === 'application/octet-stream';
      const safePdf = value => value && /\.pdf$/i.test(value.name) && (value.mime === 'application/pdf' || genericMime(value.mime));
      if (office && !safePdf(preview)) content.append(item('p','Vista previa no disponible'));
      else if (safePdf(pdf)) {
        const frame=doc.createElement('iframe'); frame.setAttribute('sandbox',''); frame.src=tauri.core.convertFileSrc(pdf.path); frame.title=`Vista previa de ${file.name}`; content.append(frame);
      } else if (['image/png','image/jpeg','image/gif','image/webp'].includes(file.mime) || (genericMime(file.mime) && /\.(png|jpe?g|gif|webp)$/i.test(file.name))) {
        const image=doc.createElement('img'); image.src=tauri.core.convertFileSrc(file.path); image.alt=file.name; content.append(image);
      } else content.append(item('p','📄','files-icon'));
      el('viewer').hidden=false;
    }
    async function deleteViewed() {
      if (!viewed || deleting || !confirmDelete(`¿Borrar ${viewed.name} de este dispositivo?`)) return;
      const file=viewed, preview=previewFor(file); deleting=true;
      el('viewer-delete').disabled=true; el('viewer-open').disabled=true; el('viewer-status').textContent='';
      let removed=false;
      try {
        await invoke('file_delete',{path:file.path}); removed=true;
        if (preview) await invoke('file_delete',{path:preview.path});
        el('viewer').hidden=true; viewed=null;
      } catch (error) {
        if (removed) { el('viewer').hidden=true; viewed=null; el('status').textContent=`No se pudo borrar la vista previa: ${String(error)}`; }
        else el('viewer-status').textContent=String(error);
      } finally { deleting=false; el('viewer-delete').disabled=false; el('viewer-open').disabled=false; refresh(); }
    }
    async function refreshOne(kind) {
      const isReceived=kind==='received', id=isReceived ? ++requestReceived : ++requestOutgoing;
      const revision=isReceived ? revisionReceived : revisionOutgoing;
      try {
        const list=await invoke(isReceived ? 'files_received' : 'files_outgoing');
        if (id !== (isReceived ? requestReceived : requestOutgoing)) return;
        if (revision !== (isReceived ? revisionReceived : revisionOutgoing)) return;
        if (isReceived) received=Array.isArray(list) ? list : []; else mergeOutgoing(Array.isArray(list) ? list : [], true);
        if (refreshError === kind) { refreshError=null; el('connection').textContent=connectionState; }
        render();
      } catch (error) { if (id !== (isReceived ? requestReceived : requestOutgoing)) return; refreshError=kind; el('connection').textContent=String(error); }
    }
    function refresh() { void refreshOne('received'); void refreshOne('outgoing'); }
    function option(value, text) { const node=doc.createElement('option'); node.value=value; node.textContent=text; destination.appendChild(node); }
    let sessionChoices = new Map(), pickerRevision = 0;
    destination.addEventListener('change',()=>{ const session=sessionChoices.has(destination.value); el('path-row').hidden=session || !destination.value.startsWith('node:'); el('note-row').hidden=!session; });
    async function choose() {
      try {
        el('status').textContent='';
        const picked=await invoke('files_pick');
        const file=picked[0];
        if (!file) return;
        const result=await invoke('files_targets');
        targets={nodes:Array.isArray(result.nodes)?result.nodes:[],controls:Array.isArray(result.controls)?result.controls:[]};
        selectedPath=file; el('selected').textContent=file.name;
        const revision=++pickerRevision, nodes=targets.nodes, sessions=new Map();
        sessionChoices=new Map();
        function renderDestinations() {
          const selected=destination.value || 'core';
          destination.replaceChildren(); option('core','Nova');
          for (const node of nodes) {
            option('node:'+node.id,node.id+(node.online?'':' (desconectado)'));
            for (const session of sessions.get(node.id) || []) {
              const value='session:'+JSON.stringify([node.id,session.id]); sessionChoices.set(value,{node:node.id,id:session.id});
              option(value,`${node.id} · ${session.title || session.id} — ${session.cwd}`);
            }
          }
          option('controls','Mis otros dispositivos'); destination.value=selected;
        }
        destination.value='core'; renderDestinations();
        el('path').value=''; el('note').value=''; el('path-row').hidden=true; el('note-row').hidden=true; el('form').hidden=false;
        for (const node of nodes.filter(node=>node.online)) {
          let timer;
          const timeout=new Promise(resolve=>{ timer=setTimeout(()=>resolve([]),5000); });
          void Promise.race([invoke('files_sessions',{node:node.id}).catch(()=>[]),timeout]).then(list=>{
            clearTimeout(timer);
            if (revision !== pickerRevision) return;
            sessions.set(node.id,Array.isArray(list) ? list : []); renderDestinations();
          });
        }
      } catch (error) { el('status').textContent=String(error); }
    }
    async function send(event) {
      event.preventDefault();
      if (!selectedPath || uploading) return;
      const choice=destination.value, session=sessionChoices.get(choice), node=!!session || choice.startsWith('node:');
      const recipients=choice==='controls' ? targets.controls.map(control=>({kind:'control',id:control.id})) : [{kind:node?'node':'core',id:session ? session.node : node?choice.slice(5):null}];
      if (!recipients.length) { el('status').textContent='No hay otros dispositivos disponibles.'; return; }
      el('submit').disabled=true; el('choose').disabled=true; el('status').textContent='';
      const failures=[];
      for (const recipient of recipients) {
        const uploadId=`files-${Date.now()}-${++sequence}`;
        uploading={id:uploadId,name:selectedPath.name,to:recipient,percent:0}; el('status').textContent='Enviando 0%'; render();
        try {
          const snapshot=recipient.kind==='core' ? await invoke('bridge_snapshot') : null;
          await invoke('file_send',{uploadId,token:selectedPath.token,toKind:recipient.kind,toId:recipient.id,destPath:node && !session ? (el('path').value.trim() || null) : null,conversation:snapshot?.conversation_id || null,session:session?.id || null,note:session ? (el('note').value || null) : null});
        } catch (error) { failures.push(`${recipient.id || 'Nova'}: ${String(error)}`); }
      }
      uploading=null; render(); el('submit').disabled=false; el('choose').disabled=false;
      if (failures.length) el('status').textContent=failures.join(' · ');
      else { el('status').textContent='Archivo enviado.'; el('form').hidden=true; selectedPath=null; }
      refresh();
    }
    const view={open(){el('dialog').hidden=false;refresh();},openViewer,recordOutgoing(file){mergeOutgoing([file]);render();},close(){if (deleting) return; el('viewer').hidden=true; viewed=null; el('dialog').hidden=true;}};
    el('open').addEventListener('click',()=>view.open()); el('close').addEventListener('click',()=>view.close());
    el('choose').addEventListener('click',()=>{ void choose(); }); el('form').addEventListener('submit',event=>{ void send(event); });
    el('cancel').addEventListener('click',()=>{ if (!uploading) { el('form').hidden=true; selectedPath=null; } });
    el('viewer-close').addEventListener('click',()=>{ if (!deleting) { el('viewer').hidden=true; viewed=null; } });
    el('viewer-open').addEventListener('click',()=>{ if (!viewed || deleting) return; const ext=(/\.([^.]+)$/.exec(viewed.name)?.[1] || '').toLowerCase(); if (['exe','msi','bat','cmd','com','ps1','vbs','js','jse','wsf','lnk','scr','sh','app','dmg','pkg','jar','reg','hta','msc','cpl','pif','url','appref-ms','html','htm','xhtml','svg','iso','img','vhd','vhdx','xll','xla','xlam','docm','xlsm','pptm','application','gadget','inf','ins','isp','mst','msp','psc1','ps1xml','psm1','website','settingcontent-ms'].includes(ext) && !confirmDelete('Este tipo de archivo puede ejecutar programas. ¿Abrirlo de todos modos?')) return; tauri.opener.openPath(viewed.path).catch(error=>{ el('viewer-status').textContent=String(error); }); });
    el('viewer-download').addEventListener('click',async()=>{ if (!viewed || deleting) return; try { el('viewer-status').textContent=''; await invoke('file_save_as',{path:viewed.path}); } catch (error) { el('viewer-status').textContent=`No se pudo descargar: ${String(error)}`; } });
    el('viewer-delete').addEventListener('click',()=>{ void deleteViewed(); });
    doc.addEventListener('keydown',event=>{ if (event.key==='Escape' && !el('viewer').hidden) { event.preventDefault(); if (!deleting) { el('viewer').hidden=true; viewed=null; } } else if (event.key==='Escape' && !el('dialog').hidden) { event.preventDefault(); view.close(); } });
    doc.addEventListener('visibilitychange',()=>{ if (!doc.hidden) refresh(); });
    async function subscribe(name, handler) { try { await listen(name, handler); } catch (error) { console.warn(`No se pudo escuchar ${name}`, error); } }
    await subscribe('files-received-changed',event=>{ revisionReceived++; received=Array.isArray(event.payload)?event.payload:[]; render(); });
    await subscribe('files-outgoing-changed',event=>{ revisionOutgoing++; mergeOutgoing(Array.isArray(event.payload)?event.payload:[], true); render(); });
    await subscribe('conn-state',event=>{ connectionRevision++; connectionState=event.payload?.state || ''; el('connection').textContent=connectionState; refreshError=null; if (connectionState === 'Conectado') refresh(); });
    const revision=connectionRevision;
    void invoke('bridge_snapshot').then(snapshot=>{ if (revision === connectionRevision && snapshot?.['conn-state']?.state) { connectionState=snapshot['conn-state'].state; if (!refreshError) el('connection').textContent=connectionState; } }).catch(()=>{});
    await subscribe('file-progress',event=>{ const p=event.payload || {}; if (uploading && p.upload_id===uploading.id) { uploading.percent=p.total ? Math.min(100,Math.floor(p.sent * 100 / p.total)) : 0; el('status').textContent=`Enviando ${uploading.percent}%`; render(); } });
    render(); refresh(); return view;
  }
  return {mount};
});
