(function () {
  'use strict';

  const api = window.novaPwa = window.novaPwa || {};
  let panel, terminalState = false;
  const messages = {
    wrong_code: 'Ese código no es correcto. Revísalo.',
    expired: 'El código ha caducado. Pide otro.',
    no_code: 'No hay ningún código activo. Pide uno en el PC.',
    too_many: 'Demasiados intentos. Pide un código nuevo.'
  };
  const unavailable = 'Nova no está disponible ahora. Inténtalo de nuevo.';

  function format(value) {
    const chars = value.toUpperCase().replace(/[^23456789ABCDEFGHJKMNPQRSTVWXYZ]/g, '').slice(0, 10);
    return chars.length > 5 ? chars.slice(0, 5) + '-' + chars.slice(5) : chars;
  }
  api.pairing = {format};

  function element(tag, text, parent) {
    const node = document.createElement(tag);
    if (text !== null) node.textContent = text;
    if (parent) parent.appendChild(node);
    return node;
  }
  function makePanel(title) {
    terminalState = true;
    if (panel) panel.remove();
    panel = element('section', null, document.body);
    panel.id = 'nova-pwa-pairing';
    panel.setAttribute('role', 'dialog');
    panel.setAttribute('aria-modal', 'true');
    panel.setAttribute('aria-labelledby', 'nova-pair-title');
    const content = element('div', null, panel);
    content.className = 'nova-pair-content';
    const image = element('img', null, content);
    image.src = '/assets/avatar-base.png'; image.alt = '';
    const heading = element('h2', title, content); heading.id = 'nova-pair-title';
    return content;
  }
  function showForm(parent) {
    const form = element('form', null, parent);
    element('p', 'En el PC, pide un código en la web de administración o con nova pwa code.', form);
    const codeLabel = element('label', 'Código', form); codeLabel.setAttribute('for', 'nova-pair-code');
    const code = element('input', null, form); code.id = 'nova-pair-code';
    code.setAttribute('autocapitalize', 'characters'); code.setAttribute('autocomplete', 'off');
    code.setAttribute('autocorrect', 'off'); code.setAttribute('spellcheck', 'false'); code.setAttribute('inputmode', 'text');
    const nameLabel = element('label', 'Nombre', form); nameLabel.setAttribute('for', 'nova-pair-name');
    const name = element('input', null, form); name.id = 'nova-pair-name'; name.value = 'iPhone'; name.maxLength = 40;
    const alert = element('p', '', form); alert.setAttribute('role', 'alert');
    const button = element('button', 'Vincular', form); button.type = 'submit';
    let sending = false;
    function update() { button.disabled = sending || format(code.value).replace('-', '').length !== 10 || !name.value.trim(); }
    code.addEventListener('input', () => {
      const position = code.selectionStart == null ? code.value.length : code.selectionStart;
      const before = format(code.value.slice(0, position));
      code.value = format(code.value);
      let caret = before.length;
      if (caret === 5 && code.value.length > 5 && position > 0 && code.value.slice(0, 5) === before) caret = 6;
      code.setSelectionRange(caret, caret);
      update();
    });
    name.addEventListener('input', update);
    form.addEventListener('submit', async event => {
      event.preventDefault();
      if (sending || button.disabled) return;
      sending = true; button.textContent = 'Vinculando…'; alert.textContent = ''; update();
      try {
        const response = await fetch('/api/pair', {method:'POST', credentials:'same-origin', headers:{'Content-Type':'application/json'}, body:JSON.stringify({code:code.value, name:name.value.trim()})});
        if (response.status === 200) { window.location.reload(); return; }
        let error;
        if (response.status !== 503) { try { error = (await response.json()).error; } catch (_) {} }
        alert.textContent = Object.prototype.hasOwnProperty.call(messages, error) ? messages[error] : unavailable;
        if (error === 'expired' || error === 'no_code' || error === 'too_many') code.value = '';
      } catch (_) { alert.textContent = unavailable; }
      sending = false; button.textContent = 'Vincular'; update(); code.focus();
    });
    update();
  }
  api.onUnpaired = function () {
    const iphone = /iPhone/i.test(navigator.userAgent);
    const content = makePanel(iphone ? 'Vincula este iPhone' : 'Vincula este dispositivo');
    const installed = navigator.standalone || (window.matchMedia && window.matchMedia('(display-mode: standalone)').matches);
    if (installed) { showForm(content); return; }
    const guide = element('div', null, content);
    const steps = element('ol', null, guide);
    for (const step of ['Pulsa Compartir', 'Elige Añadir a pantalla de inicio', 'Abre Nova desde el icono nuevo']) element('li', step, steps);
    element('p', 'Hazlo antes de vincular: la app instalada no comparte la sesión con Safari.', guide);
    const button = element('button', 'Vincular aquí de todos modos', guide); button.type = 'button'; button.className = 'nova-pair-secondary';
    button.addEventListener('click', () => { guide.remove(); showForm(content); });
  };
  api.onReplaced = function () {
    const content = makePanel('Nova está abierta en otra ventana');
    const button = element('button', 'Usar aquí', content); button.type = 'button';
    button.addEventListener('click', () => window.location.reload());
  };

  // The shim does not retain terminal state; recognize its fallback and check the session once.
  if (document.body.textContent === 'Nova está abierta en otra ventana') api.onReplaced();
  else if (document.body.textContent === 'Este dispositivo ya no está emparejado.') api.onUnpaired();
  else fetch('/api/session', {credentials:'same-origin', cache:'no-store'}).then(response => response.ok ? response.json() : null).then(session => {
    if (!terminalState && session && !session.paired) api.onUnpaired();
  }).catch(() => {});
})();
