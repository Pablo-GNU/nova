const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
window.avatarView = window.Avatar.mount(document, window.AvatarNative.createTransport(invoke, () => window.__TAURI__.window.getCurrentWindow().startDragging()));
const reportError = error => { document.getElementById('feedback').textContent = String(error); };
window.AvatarNative.connect(window.avatarView, listen, invoke, {onError:reportError}).catch(reportError);
