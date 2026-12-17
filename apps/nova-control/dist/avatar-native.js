(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.AvatarNative = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function createTransport(invoke) {
    return {
      send: text => invoke('chat_send', {text}),
      answer: (ask, value) => invoke('answer_ask', {node:ask.node, session:ask.session, questionId:ask.question_id, attentionId:ask.attention_id, value}),
      resolve: ask => invoke('resolve_ask', {attentionId:ask.attention_id})
    };
  }
  return {createTransport};
});
