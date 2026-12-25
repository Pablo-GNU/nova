(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.AvatarGesture = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function gesture({pending = false, running = false, text = false, tool = false, audio = false, attention = false, error = false} = {}) {
    if (attention) return 'attention';
    if (error) return 'idle';
    if (audio || (running && text && !tool)) return 'speaking';
    if (pending || running || tool) return 'thinking';
    return 'idle';
  }
  return {gesture};
});
