(function () {
  'use strict';
  const {invoke} = window.__TAURI__.core, {listen} = window.__TAURI__.event;
  const widget = document.body.dataset.surface === 'widget';
  window.Attention.mount(document, {
    list: () => invoke('attention_list'),
    answer: (attentionId, value) => invoke('attention_answer', {attentionId, value}),
    dismiss: attentionId => invoke('attention_dismiss', {attentionId})
  }, listen, {onOpen(open) {
    if (!widget) return;
    window.dispatchEvent(new CustomEvent('attention-modal', {detail:{open}}));
  }}).catch(error => console.warn('No se pudieron cargar las notificaciones', error));
})();
