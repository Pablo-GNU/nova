(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.DeepLinkRouter = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function parse(value) {
    if (typeof value !== 'string') return null;
    const match = /^nova:\/\/notifications(?:\/([1-9][0-9]*))?\/?$/i.exec(value);
    if (!match) return null;
    const id = match[1] === undefined ? null : Number(match[1]);
    return id !== null && !Number.isSafeInteger(id) ? null : {id};
  }
  async function start({listen, current, view}) {
    const received = new Set();
    async function route(urls) {
      for (const url of Array.isArray(urls) ? urls : []) {
        const target = parse(url);
        if (target) (await view).open(target.id);
      }
    }
    await listen(urls => {
      for (const url of Array.isArray(urls) ? urls : []) received.add(url);
      return route(urls);
    });
    const initial = await current();
    await route(Array.isArray(initial) ? initial.filter(url => !received.has(url)) : []);
    return route;
  }
  return {parse, start};
});
