export function shouldPoll(job) { return job?.state === 'running'; }
export function jobConflict(error) {
  return brainMessage({ state: error === 'turn' ? 'refused' : 'running' });
}
export function jobLines(job) { return (job?.lines || []).slice(-200).join('\n'); }
export function brainMessage(job) {
  switch (job?.state) {
    case 'running': return { title: 'Estoy trabajando…', detail: 'Puedes seguir el progreso aquí.' };
    case 'done': return { title: 'Ya he terminado.', detail: 'Todo está listo.' };
    case 'failed': return { title: 'No ha salido bien.',
      detail: 'La versión anterior sigue ahí. Puedes ver el detalle abajo.' };
    case 'refused': return { title: 'Ahora no puedo.',
      detail: 'Hay una conversación en curso. Espera a que termine.' };
    default: return { title: 'Mi cerebro', detail: 'Aquí puedes cuidar de mi cerebro.' };
  }
}
