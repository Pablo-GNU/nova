// Standalone preview only: no Tauri runtime or network required.
window.__TAURI__ = {
  core: {invoke: async command => command === 'settings_get' ? {platform: 'mobile', os: 'ios'} : null},
  event: {listen: async () => () => {}}
};
