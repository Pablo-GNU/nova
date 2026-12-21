(function () {
  'use strict';
  const {invoke} = window.__TAURI__.core, {listen} = window.__TAURI__.event;
  const widget = document.body.dataset.surface === 'widget';
  const view = window.Attention.mount(document, {
    list: () => invoke('attention_list'),
    answer: (attentionId, value) => invoke('attention_answer', {attentionId, value}),
    dismiss: attentionId => invoke('attention_dismiss', {attentionId})
  }, listen, {onOpen(open) {
    if (!widget) return;
    window.dispatchEvent(new CustomEvent('attention-modal', {detail:{open}}));
  }});
  view.catch(error => console.warn('No se pudieron cargar las notificaciones', error));
  if (!widget) {
    const deepLink = window.__TAURI__.deepLink;
    if (deepLink) window.DeepLinkRouter.start({listen: deepLink.onOpenUrl, current: deepLink.getCurrent, view})
      .catch(error => console.warn('No se pudo registrar el enlace de notificaciones', error));
  }
})();
