(function () {
  'use strict';
  const {invoke} = window.__TAURI__.core, {listen} = window.__TAURI__.event;
  const widget = document.body.dataset.surface === 'widget';
  const view = window.Attention.mount(document, {
    list: () => invoke('attention_list'),
    answer: (attentionId, answer) => invoke('attention_answer', {attentionId, ...(typeof answer === 'string' ? {value:answer} : answer)}),
    dismiss: attentionId => invoke('attention_dismiss', {attentionId})
  }, listen, {onSchedule: widget ? null : id => window.DeepLinkRouter.route([`nova://schedules/${id}`], {view, schedules:window.schedulesView})
    .catch(error => console.warn('No se pudo abrir la ejecución', error)), onOpen(open) {
    if (!widget) return;
    window.dispatchEvent(new CustomEvent('attention-modal', {detail:{open}}));
  }});
  window.openAttentionItem = id => view.then(attention => attention.openItem(id));
  view.catch(error => console.warn('No se pudieron cargar las notificaciones', error));
  if (!widget) {
    const deepLink = window.__TAURI__.deepLink;
    if (deepLink) window.DeepLinkRouter.start({listen: deepLink.onOpenUrl, current: deepLink.getCurrent, view, schedules:window.schedulesView, files:window.filesView})
      .catch(error => console.warn('No se pudo registrar el enlace de notificaciones', error));
  }
})();
