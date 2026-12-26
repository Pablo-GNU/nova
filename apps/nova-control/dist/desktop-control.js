(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) {
    root.DesktopControl = api;
    const {invoke} = root.__TAURI__.core, {listen} = root.__TAURI__.event;
    void api.mount(document, {
      snapshot: () => invoke('desktop_snapshot'),
      answer: (requestId, accept) => invoke('desktop_answer', {requestId, accept}),
      stop: node => invoke('desktop_stop', {node}),
      dequeue: queueId => invoke('desktop_dequeue', {queueId})
    }, listen).catch(error => console.warn('No se pudo iniciar el control remoto', error));
  }
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  async function mount(doc, transport, listen, options = {}) {
    const el = id => doc.getElementById(id);
    const dialog=el('desktop-dialog'), request=el('desktop-request'), time=el('desktop-time');
    const banner=el('desktop-banner'), active=el('desktop-active'), all=el('desktop-stop-all'), status=el('desktop-status');
    const queueView=doc.createElement('div'); queueView.className='desktop-queue'; banner.append(queueView);
    const win=doc.defaultView;
    if (win && win.ResizeObserver) {
      const observer=new win.ResizeObserver(() => {
        banner.parentElement.style.setProperty('--remote-banner-height', `${banner.offsetHeight}px`);
        win.dispatchEvent(new win.Event('resize'));
      });
      observer.observe(banner);
    }
    const now=options.now || Date.now;
    let snapshot={pending:[],active:[]}, revision=0, deadline=0;
    function setSnapshot(value) {
      snapshot=value;
      const received=now(), pending=snapshot.pending[0];
      // Current ControlDesktopChanged carries only expires_ms; use optional core time
      // or remaining_ms when supplied by a newer bridge, otherwise local wall time.
      deadline=!pending ? 0 : Number.isFinite(snapshot.server_time_ms) ? received + pending.expires_ms - snapshot.server_time_ms :
        Number.isFinite(pending.remaining_ms) ? received + pending.remaining_ms : pending.expires_ms;
    }
    function updateCountdown() {
      const pending=snapshot.pending[0];
      const seconds=pending ? Math.max(0, Math.ceil((deadline-now())/1000)) : 0;
      time.textContent=pending ? `Tiempo restante: ${Math.floor(seconds/60)}:${String(seconds%60).padStart(2,'0')}` : '';
    }
    function render() {
      const pending=snapshot.pending[0];
      const queue=snapshot.queue || [];
      dialog.hidden=!pending; banner.hidden=!snapshot.active.length && !queue.length;
      request.textContent=pending ? `${pending.controller} quiere controlar ${pending.node}` : '';
      updateCountdown();
      active.replaceChildren();
      for (const session of snapshot.active) {
        const row=doc.createElement('div'), label=doc.createElement('span'), button=doc.createElement('button');
        label.textContent=`${session.node} — ${session.controller}`;
        label.title=label.textContent;
        label.setAttribute('aria-label',label.textContent);
        button.type='button'; button.className='desktop-stop'; button.textContent='Parar';
        button.addEventListener('click',()=>{ void action(()=>transport.stop(session.node)); });
        row.append(label,button); active.append(row);
      }
      all.hidden=snapshot.active.length<2;
      queueView.replaceChildren();
      if (queue.length) {
        const heading=doc.createElement('strong'); heading.textContent='En cola'; queueView.append(heading);
        for (const entry of queue) {
          const row=doc.createElement('div'), label=doc.createElement('span'), button=doc.createElement('button');
          label.textContent=`${entry.controller} espera para ${entry.node} (posición ${entry.position})`;
          label.title=label.textContent;
          label.setAttribute('aria-label',label.textContent);
          button.type='button'; button.className='desktop-stop'; button.textContent='Quitar';
          button.addEventListener('click',()=>{ void action(()=>transport.dequeue(entry.queue_id)); });
          row.append(label,button); queueView.append(row);
        }
      }
    }
    async function action(fn) { try { status.textContent=''; await fn(); } catch (error) { status.textContent=String(error); } }
    el('desktop-allow').addEventListener('click',()=>{ const p=snapshot.pending[0]; if(p) void action(()=>transport.answer(p.request_id,true)); });
    el('desktop-reject').addEventListener('click',()=>{ const p=snapshot.pending[0]; if(p) void action(()=>transport.answer(p.request_id,false)); });
    all.addEventListener('click',()=>{ void action(()=>transport.stop(null)); });
    await listen('desktop-changed',event=>{ revision++; setSnapshot(event.payload); status.textContent=''; render(); });
    const before=revision;
    try { const initial=await transport.snapshot(); if(before===revision) { setSnapshot(initial); render(); } }
    catch(error) { status.textContent=String(error); }
    (options.interval || setInterval)(updateCountdown,1000);
    return {render};
  }
  return {mount};
});
