export function routeFor(hash) {
  const route = hash.replace(/^#/, '');
  return ['inicio', 'dispositivos', 'cerebro', 'actividad'].includes(route) ? route : 'inicio';
}
