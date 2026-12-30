(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.AvatarNative = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function createTransport(invoke, startDragging) {
    return {
      startDragging: () => startDragging(),
      openMain: () => invoke('avatar_open_main'),
      resize: (width, height) => invoke('avatar_resize', {width, height}),
      send: text => invoke('chat_send', {text}),
      listAttention: () => invoke('attention_list'),
      answer: (ask, answer) => invoke('answer_ask', {node:ask.node, session:ask.session, questionId:ask.question_id, attentionId:ask.attention_id, ...(typeof answer === 'string' ? {value:answer} : answer)}),
      resolve: ask => invoke('resolve_ask', {attentionId:ask.attention_id})
    };
  }
  async function connect(view, listen, invoke, options = {}) {
    let loading = true, connectionState, refreshRequested = false;
    const pending = [], registered = new Set(), maxPending = 1000;
    const sleep = options.sleep || (ms => new Promise(resolve => setTimeout(resolve, ms)));
    const receive = (type, payload) => {
      const connected = type === 'conn-state' && payload && payload.state === 'Conectado';
      const transition = (connected && connectionState !== 'Conectado') || type === 'widget-visible' || type === 'conversation-sync';
      if (type === 'conversation-sync') { if (loading) refreshRequested = true; else void refresh(); return; }
      if (type === 'conn-state') connectionState = payload && payload.state;
      if (loading && type === 'widget-visible') {
        view.dispatch({type, payload});
        refreshRequested = true;
        return;
      }
      if (loading) {
        if (pending.length === maxPending) { pending.shift(); console.warn('Avatar: dropped oldest buffered event'); }
        pending.push({type, payload});
        if (transition) refreshRequested = true;
      } else {
        view.dispatch({type, payload});
        if (transition) void refresh();
      }
    };
    async function refresh() {
      if (loading && registered.size === 10) { refreshRequested = true; return; }
      loading = true;
      let attempt = 0;
      for (;;) {
      try {
        for (const type of ['chat-event', 'nova-push', 'attention-changed', 'pairing', 'conn-state', 'main-visible', 'widget-visible', 'conversation-sync', 'voice-state', 'style-changed']) {
          if (!registered.has(type)) {
            await listen(type, event => receive(type, event.payload));
            registered.add(type);
          }
        }
        const snapshot = await invoke('bridge_snapshot');
        if (view.resetSnapshot) view.resetSnapshot();
        for (const message of snapshot.messages || []) {
          if (message.role !== 'assistant') continue;
          const kind = message.status === 'queued' ? 'queued' : message.status === 'running' ? 'delta' : 'final';
          view.dispatch({type:message.origin === 'push' ? 'nova-push' : 'chat-event', snapshot:true, payload:{kind, chat_id:message.chat_id, text:message.text, asks:message.asks, position:message.position, messages:[message]}});
        }
        if (view.snapshotVersion) view.snapshotVersion(snapshot.transcript_version);
        for (const type of ['pairing', 'conn-state', 'style-changed']) {
          if (snapshot[type] && !pending.some(event => event.type === type)) {
            view.dispatch({type, payload:snapshot[type]});
            if (type === 'conn-state') connectionState = snapshot[type].state;
          }
        }
        const refreshAfter = refreshRequested;
        refreshRequested = false;
        loading = false;
        for (const event of pending.splice(0)) {
          if (event.type === 'main-visible' || event.type === 'widget-visible' || event.type === 'attention-changed' || !Number.isSafeInteger(snapshot.transcript_version) || !Number.isSafeInteger(event.payload.version) || event.payload.version > snapshot.transcript_version) view.dispatch(event);
          else if (event.type === 'nova-push' && view.snapshotPush) view.snapshotPush(event.payload);
        }
        if (refreshAfter) await refresh();
        return;
      } catch (error) {
        if (options.onError) options.onError(error);
        const delay = attempt === 0 ? 100 : Math.min(30000, 500 * 2 ** (attempt - 1));
        attempt++;
        await sleep(delay);
      }
      }
    }
    if (view.setRefresh) view.setRefresh(() => { void refresh(); });
    await refresh();
  }
  return {createTransport, connect};
});
