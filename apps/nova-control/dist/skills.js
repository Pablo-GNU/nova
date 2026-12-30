(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.Skills = api;
    root.skillsView = api.mount(document, api.client(root.__TAURI__.core.invoke));
    root.skillsView.catch(() => console.warn('No se pudo iniciar Skills'));
  }
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function client(invoke) {
    return {list: () => invoke('skills_get', {name:null}), get: name => invoke('skills_get', {name}), set: (name, enabled) => invoke('skill_set', {name, enabled}), delete: name => invoke('skill_delete', {name})};
  }
  async function mount(doc, transport, options = {}) {
    const items=doc.getElementById('skill-items'), status=doc.getElementById('skill-status');
    const confirmDelete=options.confirm || (message => window.confirm(message));
    let skills=[], revision=0, busy=false, reloadWanted=false, expanded=null, instructions='';
    const el=(tag,text,cls)=>{const node=({button:()=>doc.createElement('button'),section:()=>doc.createElement('section'),strong:()=>doc.createElement('strong'),p:()=>doc.createElement('p'),span:()=>doc.createElement('span'),pre:()=>doc.createElement('pre')})[tag](); if (text!==undefined) node.textContent=text; if (cls) node.className=cls; return node;};
    const unsupported=error=>/unknown command|command \S+ not found|not supported|unsupported|no such method|actualiza/i.test(String(error?.message || error));
    const missing=error=>/not_found|No existe esa skill/i.test(String(error?.message || error));
    const fail=(error,message)=>{status.textContent=unsupported(error) ? 'Actualiza Nova para usar las skills' : message;};
    function valid(result) { if (result?.ok===false) throw new Error(`${result.error?.code || ''} ${result.error?.message || 'Error'}`); if (!Array.isArray(result?.skills)) throw new Error('Respuesta inválida'); return result.skills; }
    function render() {
      items.replaceChildren();
      if (!skills.length) items.append(el('p','Todavía no hay ninguna. Dile a Nova «apréndete esto» y te la propondrá.'));
      for (const skill of skills) {
        const card=el('section',undefined,'schedule-card');
        card.append(el('strong',skill.name),el('p',skill.description),el('span',skill.enabled ? 'Activa' : 'Desactivada',skill.enabled ? 'schedule-chip' : 'schedule-chip skill-disabled'));
        const button=(label,action)=>{const node=el('button',label,'comic-button'); node.type='button'; node.disabled=busy; node.setAttribute('aria-label',`${label} ${skill.name}`); node.addEventListener('click',action); card.append(node); return node;};
        const view=button(expanded===skill.name ? 'Ocultar' : 'Ver',async()=>{
          if (busy) return;
          if (expanded===skill.name) {expanded=null; instructions=''; render(); return;}
          busy=true; const before=++revision; status.textContent=''; render();
          try {const result=valid(await transport.get(skill.name)); const found=result.find(item=>item.name===skill.name); if (!found || typeof found.instructions!=='string') throw new Error('Respuesta inválida'); if (before===revision) {expanded=skill.name; instructions=found.instructions;}}
          catch(error) {if (before===revision) {if (missing(error)) {status.textContent='Esa skill ya no existe'; reloadWanted=true;} else fail(error,'No se pudieron cargar las instrucciones.');}}
          finally {await finishAction();}
        });
        view.setAttribute('aria-expanded',String(expanded===skill.name));
        button(skill.enabled ? 'Desactivar' : 'Activar',()=>mutate(()=>transport.set(skill.name,!skill.enabled),'No se pudo cambiar la skill.'));
        button('Borrar',()=>{if (!busy && confirmDelete(`¿Borrar «${skill.name}»? Nova dejará de saber hacerlo.`)) return mutate(()=>transport.delete(skill.name),'No se pudo borrar la skill.');});
        if (expanded===skill.name) card.append(el('pre',instructions,'skill-instructions'));
        items.append(card);
      }
    }
    async function mutate(action,message) {
      if (busy) return; busy=true; const before=++revision; status.textContent=''; render();
      try {const result=valid(await action()); if (before===revision) {skills=result; expanded=null; instructions='';}}
      catch(error) {if (before===revision) {if (missing(error)) {status.textContent='Esa skill ya no existe'; reloadWanted=true;} else fail(error,message);}}
      finally {await finishAction();}
    }
    async function finishAction() {
      busy=false; render();
      if (reloadWanted) {reloadWanted=false; await load(false);}
    }
    async function load(clearStatus) {
      const before=++revision; if (clearStatus) status.textContent='';
      try {const result=valid(await transport.list()); if (before===revision) {skills=result; expanded=null; instructions=''; render();}}
      catch(error) {if (before===revision && (clearStatus || !status.textContent)) fail(error,'No se pudieron cargar las skills.');}
    }
    async function open() {
      if (busy) {reloadWanted=true; return;}
      await load(true);
    }
    return {open};
  }
  return {client,mount};
});
