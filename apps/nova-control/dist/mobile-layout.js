(() => {
  'use strict';
  const root = document.documentElement;
  window.__TAURI__.core.invoke('settings_get').then(settings => {
    const mobile = settings && settings.platform === 'mobile';
    root.classList.toggle('platform-mobile', mobile);
    if (!mobile) return;
    const history = document.querySelector('.history-scroll');
    const stage = document.querySelector('.stage');
    if (history && stage && window.ResizeObserver) {
      let atBottom = history.scrollHeight - history.clientHeight - history.scrollTop <= 24;
      history.addEventListener('scroll', () => {
        atBottom = history.scrollHeight - history.clientHeight - history.scrollTop <= 24;
      });
      const observer = new ResizeObserver(() => {
        if (atBottom) history.scrollTop = history.scrollHeight;
      });
      observer.observe(history);
      observer.observe(stage);
      const voiceStatus = document.querySelector('#voice-status');
      if (voiceStatus) observer.observe(voiceStatus);
      let observedBubble;
      const observeBubble = () => {
        const bubble = stage.querySelector('.nova-line');
        if (bubble && bubble !== observedBubble) {
          if (observedBubble) observer.unobserve(observedBubble);
          observedBubble = bubble;
          observer.observe(bubble);
        }
      };
      new MutationObserver(observeBubble).observe(stage, {childList:true});
      observeBubble();
    }
    const status = document.querySelector('#voice-status');
    if (status && stage) {
      stage.appendChild(status);
      let timer;
      const dismiss = () => { clearTimeout(timer); status.textContent = ''; };
      status.addEventListener('click', dismiss);
      new MutationObserver(() => {
        clearTimeout(timer);
        if (status.dataset.state === 'error' && status.textContent) timer = setTimeout(dismiss, 5000);
      }).observe(status, {childList:true, characterData:true, subtree:true, attributes:true, attributeFilter:['data-state']});
    }
    if (!window.visualViewport) return;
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
