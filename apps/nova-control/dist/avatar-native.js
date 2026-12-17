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
  async function connect(view, listen, invoke) {
    let loading = true;
    const pending = [];
    const receive = (type, payload) => {
      if (loading) pending.push({type, payload});
      else view.dispatch({type, payload});
    };
    for (const type of ['chat-event', 'nova-push', 'attention-changed', 'pairing', 'conn-state']) {
      await listen(type, event => receive(type, event.payload));
    }
    const snapshot = await invoke('bridge_snapshot');
    for (const message of snapshot.messages || []) {
      if (message.role !== 'assistant') continue;
      view.dispatch({type:message.origin === 'push' ? 'nova-push' : 'chat-event', payload:{kind:'final', chat_id:message.chat_id, text:message.text, asks:message.asks}});
    }
    for (const type of ['pairing', 'conn-state']) {
      if (snapshot[type] && !pending.some(event => event.type === type)) view.dispatch({type, payload:snapshot[type]});
    }
    loading = false;
    for (const event of pending) {
      if (event.type === 'attention-changed' || !Number.isSafeInteger(snapshot.transcript_version) || !Number.isSafeInteger(event.payload.version) || event.payload.version > snapshot.transcript_version) view.dispatch(event);
    }
  }
  return {createTransport, connect};
});
