(() => {
  // The shared mobile mock supplies invoke/listen; this preview needs desktop assets.
  window.__TAURI__.core.convertFileSrc = path => path;
  const params = new URLSearchParams(window.location.search);
  for (const [param, property] of [['w', '--preview-width'], ['h', '--preview-height']]) {
    const value = Number(params.get(param));
    if (Number.isFinite(value) && value > 0) document.documentElement.style.setProperty(property, `${value}px`);
  }
  const frame = document.querySelector('#workspace');
  const remote = params.get('remote');
  const active = remote ? [{node:'equipo', controller:'Nova'}] : [];
  if (remote === '2') active.push({node:'otro equipo', controller:'gentle'});
  const queue = remote === 'queue' ? [{queue_id:1, node:'equipo', controller:'agente',
    position:1}] : [];
  const invoke = window.__TAURI__.core.invoke;
  window.__TAURI__.core.invoke = (command, args) => command === 'desktop_snapshot'
    ? Promise.resolve({pending:[], active, queue}) : invoke(command, args);
  const badge = document.querySelector('#attention-badge');
  if (params.get('badge')) {
    badge.hidden = false;
    badge.textContent = `⚑ ${params.get('badge')}`;
  }
  if (params.get('dialog') === '1') {
    document.querySelector('#attention-dialog').hidden = false;
    document.querySelector('#attention-items').textContent = 'Notificación de ejemplo';
  }
  document.querySelector('#attention-close').addEventListener('click', () => {
    document.querySelector('#attention-dialog').hidden = true;
  });
  Comic.init(frame);
  window.addEventListener('resize', () => Comic.relayout());
  Comic.addHistory({who: 'user', text: 'Nova, envíame los archivos.'});
  Comic.setCurrent({text: 'He enviado los archivos:', attachments: [
    {name: 'faro.xlsx', size: 6 * 1024},
    {name: 'faro.pdf', size: 16 * 1024},
    {name: 'faro.png', path: 'assets/avatar-base.png', mime: 'image/png'},
    {name: 'faro.docx', size: 5 * 1024},
    {name: 'faro.vista-previa.pdf'},
    {name: 'costa.pptx', size: 8 * 1024},
  ]});
  Comic.setState('idle');
})();
