export function routeFor(hash) {
  const route = hash.replace(/^#/, '');
  return ['inicio', 'dispositivos', 'cerebro', 'actividad', 'copias', 'reiniciar'].includes(route) ? route : 'inicio';
}
