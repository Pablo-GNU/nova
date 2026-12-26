export function createPoller({ request, route, hidden, render, offline, expire,
  setTimer = setTimeout, clearTimer = clearTimeout }) {
  let timer;
  let generation = 0;
  function pause() {
    generation++;
    if (timer !== undefined) clearTimer(timer);
    timer = undefined;
  }
  async function refresh() {
    pause();
    if (hidden()) return;
    const current = route();
    if (current !== 'inicio' && current !== 'cerebro') return;
    const id = generation;
    let delay = 10000;
    try {
      const result = await request(current);
      if (id !== generation || hidden()) return;
      if (result.status === 401) { expire(); return; }
      if (result.status !== 200 || !result.data) throw Error('unavailable');
      render(current, result.data);
      if (current === 'cerebro' && result.data.job?.state === 'running') delay = 1000;
    } catch {
      if (id !== generation || hidden()) return;
      offline();
    }
    if (id === generation && !hidden()) timer = setTimer(refresh, delay);
  }
  return { refresh, pause };
}
