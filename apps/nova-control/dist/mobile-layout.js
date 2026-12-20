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
      let stick = true, userActive = false, previousTop = history.scrollTop, programmaticTop = null;
      let retry;
      const writeBottom = () => {
        history.scrollTop = history.scrollHeight;
        previousTop = history.scrollTop;
        programmaticTop = previousTop;
      };
      const pin = () => {
        if (!stick) return;
        requestAnimationFrame(() => { if (stick) writeBottom(); });
        clearTimeout(retry);
        retry = setTimeout(() => { if (stick) writeBottom(); }, 120);
      };
      const userInput = () => { userActive = true; programmaticTop = null; previousTop = history.scrollTop; };
      for (const event of ['touchstart', 'wheel', 'pointerdown', 'keydown']) history.addEventListener(event, userInput, {passive:true});
      history.addEventListener('scroll', () => {
        const top = history.scrollTop;
        if (programmaticTop !== null && top === programmaticTop) {
          programmaticTop = null;
          previousTop = top;
          return;
        }
        if (userActive) {
          if (history.scrollHeight - history.clientHeight - top <= 24) stick = true;
          else if (top < previousTop) stick = false;
        }
        previousTop = top;
      });
      window.__novaFollowOwnMessage = () => { stick = true; userActive = false; pin(); };
      const observer = new ResizeObserver(pin);
      observer.observe(history);
      observer.observe(stage);
      for (const selector of ['#voice-status', '#toast']) {
        const node = document.querySelector(selector);
        if (node) observer.observe(node);
      }
      const contentObserver = new MutationObserver(pin);
      contentObserver.observe(history, {childList:true, characterData:true, subtree:true});
      let observedBubble;
      const observeBubble = () => {
        const bubble = stage.querySelector('.nova-line');
        if (bubble && bubble !== observedBubble) {
          if (observedBubble) observer.unobserve(observedBubble);
          observedBubble = bubble;
          observer.observe(bubble);
          contentObserver.observe(bubble, {childList:true, characterData:true, subtree:true});
        }
        pin();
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
