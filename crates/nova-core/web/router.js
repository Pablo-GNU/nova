export function routeFor(hash) {
  const route = hash.replace(/^#/, '');
  return ['inicio', 'dispositivos', 'cerebro', 'actividad', 'reiniciar'].includes(route) ? route : 'inicio';
}
