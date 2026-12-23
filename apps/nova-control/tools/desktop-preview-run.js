(() => {
  // The shared mobile mock supplies invoke/listen; this preview needs desktop assets.
  window.__TAURI__.core.convertFileSrc = path => path;
  const params = new URLSearchParams(window.location.search);
  for (const [param, property] of [['w', '--preview-width'], ['h', '--preview-height']]) {
    const value = Number(params.get(param));
    if (Number.isFinite(value) && value > 0) document.documentElement.style.setProperty(property, `${value}px`);
  }
  const frame = document.querySelector('#workspace');
  Comic.init(frame);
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
