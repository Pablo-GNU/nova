// The native window adapter supplies this interface in T10b-2.
window.avatarView = window.Avatar.mount(document, window.avatarTransport || {
  send: async () => { throw new Error('Transporte no disponible'); },
  answer: async () => { throw new Error('Transporte no disponible'); },
  resolve: async () => { throw new Error('Transporte no disponible'); }
});
