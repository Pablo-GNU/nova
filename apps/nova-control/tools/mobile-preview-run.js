(() => {
  const frame = document.querySelector('#workspace');
  const history = frame.querySelector('.history-scroll');
  const status = document.querySelector('#voice-status');
  const output = document.querySelector('#preview-boxes');
  Comic.init(frame);
  const messages = [
    ['user', 'Hola Nova, ¿qué tal?'], ['nova', 'Muy bien, ¿en qué puedo ayudarte?'],
    ['user', 'Cuéntame algo sobre la naturaleza.'], ['nova', 'Las abejas tienen una vida social fascinante.'],
    ['user', '¿Cómo encuentran las flores?'], ['nova', 'Usan señales visuales y aromas para encontrarlas.'],
    ['user', '¿Y cómo se avisan entre ellas?'], ['nova', 'Comparten información con las demás.'],
    ['user', 'cuentame algo mas']
  ];
  for (const [who, text] of messages) Comic.addHistory({who, text});
  Comic.setCurrent({text: 'Las abejas se comunican mediante una danza que indica la dirección y distancia de las flores.'});
  function measure() {
    const bubble = frame.querySelector('.nova-line');
    const selectors = {history, last: history.lastElementChild, stage: frame.querySelector('.stage'), art: frame.querySelector('.art'), bubble, bubbleSvg: bubble.querySelector('svg'), status};
    const lines = Object.entries(selectors).map(([name, element]) => {
      const r = element.getBoundingClientRect(), s = getComputedStyle(element);
      return `${name}: top=${r.top.toFixed(1)} bottom=${r.bottom.toFixed(1)} height=${r.height.toFixed(1)} position=${s.position} margin-top=${s.marginTop} transform=${s.transform}`;
    });
    lines.push(`scrollTop=${history.scrollTop} scrollHeight=${history.scrollHeight} clientHeight=${history.clientHeight}`);
    output.textContent = lines.join('\n');
  }
  function setState(mode) {
    status.dataset.state = mode === 'error' ? 'error' : '';
    status.textContent = mode === 'error' ? 'No se pudo reproducir el audio.' : mode === 'speaking' ? 'Hablando…' : '';
    Comic.setState(mode === 'speaking' ? 'speaking' : 'idle');
    requestAnimationFrame(() => { history.scrollTop = history.scrollHeight; requestAnimationFrame(measure); });
  }
  document.querySelectorAll('[data-preview]').forEach(button => button.addEventListener('click', () => setState(button.dataset.preview)));
  requestAnimationFrame(() => setState('idle'));
})();
