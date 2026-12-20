(() => {
  'use strict';
  const root = document.documentElement;
  window.__TAURI__.core.invoke('settings_get').then(settings => {
    const mobile = settings && settings.platform === 'mobile';
    root.classList.toggle('platform-mobile', mobile);
    if (!mobile || !window.visualViewport) return;
    const viewport = window.visualViewport;
    const resize = () => {
      root.style.setProperty('--mobile-viewport-height', `${viewport.height}px`);
      root.style.setProperty('--mobile-viewport-top', `${viewport.offsetTop}px`);
    };
    viewport.addEventListener('resize', resize);
    viewport.addEventListener('scroll', resize);
    resize();
  }).catch(error => console.warn('No se pudo identificar la plataforma', error));
})();
