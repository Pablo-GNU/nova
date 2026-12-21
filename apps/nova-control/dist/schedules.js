(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.Schedules = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function client(invoke) {
    return {
      list: () => invoke('schedule_list'),
      upsert: task => invoke('schedule_upsert', {task}),
      delete: id => invoke('schedule_delete', {id}),
      enable: (id, enabled) => invoke('schedule_enable', {id, enabled}),
      runNow: id => invoke('schedule_run_now', {id}),
      runs: (id, limit) => invoke('schedule_runs', {id, limit})
    };
  }
  return {client};
});
