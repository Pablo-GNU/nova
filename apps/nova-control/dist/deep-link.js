(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.DeepLinkRouter = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function parse(value) {
    if (typeof value !== 'string') return null;
    if (/^nova:\/\/files\/?$/i.test(value)) return {kind:'files'};
    const schedule = /^nova:\/\/schedules(?:\/([A-Za-z0-9_-]+))?\/?$/i.exec(value);
    if (schedule) return {kind:'schedules',id:schedule[1] || null};
    const match = /^nova:\/\/notifications(?:\/([1-9][0-9]*))?\/?$/i.exec(value);
    if (!match) return null;
    const id = match[1] === undefined ? null : Number(match[1]);
    return id !== null && !Number.isSafeInteger(id) ? null : {id};
  }
  async function route(urls, {view, schedules, files}) {
    for (const url of Array.isArray(urls) ? urls : []) {
      const target = parse(url);
      if (!target) continue;
      if (target.kind === 'files') {
        (await files).open();
      } else if (target.kind === 'schedules') {
        const screen=await schedules;
        if (target.id === null) await screen.open();
        else await screen.openRun(target.id);
      } else (await view).open(target.id);
    }
  }
  async function start({listen, current, view, schedules, files}) {
    const received = new Set();
    const dispatch = urls => route(urls, {view,schedules,files});
    await listen(urls => {
      for (const url of Array.isArray(urls) ? urls : []) received.add(url);
      return dispatch(urls);
    });
    const initial = await current();
    await dispatch(Array.isArray(initial) ? initial.filter(url => !received.has(url)) : []);
    return dispatch;
  }
  return {parse, route, start};
});
