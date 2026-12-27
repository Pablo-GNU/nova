export function providerStatus(connected) {
  if (connected == null) return 'No se sabe';
  return connected ? 'Proveedor conectado' : 'Proveedor no conectado';
}
export function startedAt(timestamp, now = new Date()) {
  const start = new Date(timestamp * 1000);
  if (start.toDateString() === now.toDateString()) {
    return `las ${String(start.getHours()).padStart(2, '0')}:${String(start.getMinutes()).padStart(2, '0')}`;
  }
  return `el ${start.getDate()} de ${start.toLocaleString('es', { month: 'long' })}`;
}
export function homeMessage(data, now = new Date()) {
  if (!data) return { title: 'No puedo hablar con Nova.', detail: 'Comprueba la conexión.' };
  if (data.brain.state === 'down') return { title: 'El cerebro no responde.',
    detail: 'Puedes reiniciar Nova desde el menú Más.' };
  if (data.brain.state === 'starting') return { title: 'Me estoy despertando…',
    detail: 'El cerebro está arrancando.', thinking: true };
  if (data.pending > 0) return { title: 'Te necesito un momento.',
    detail: data.pending === 1 ? 'Hay un permiso esperando. Apruébalo en el móvil o en el PC.' :
      `Hay ${data.pending} permisos esperando. Apruébalos en el móvil o en el PC.` };
  if (data.brain.provider === false) return { title: 'Me falta conectar un proveedor.',
    detail: 'Hazlo en Cerebro.' };
  return { title: 'Todo va bien.', detail: `Llevo despierta desde ${startedAt(data.started_at, now)}.` };
}
