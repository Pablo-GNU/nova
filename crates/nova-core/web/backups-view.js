import { describe, itemLabel, downloadHref } from './backups.js';

export function createBackupsView({ page, element, card, button, speech, flow, now = Date.now }) {
  let view, mode = null, lastAction = null, rowsKey = null, previousConfirming = null;
  let errorNode, lastNode, alerts, runButton, rows, formControls;

  function action(name, fn) { return (...args) => { lastAction = name; return fn(...args); }; }
  function errorParagraph() {
    const node = element('p', '', 'backup-error');
    node.setAttribute('role', 'alert');
    return node;
  }
  function note() {
    return element('p', 'No incluyen los archivos recibidos ni los programas de voz. Para restaurar hay que entrar en el servidor: está explicado en la documentación.', 'muted');
  }
  function makeForm(configured) {
    const form = element('form');
    const inputs = [];
    function field(label, type, autocomplete) {
      const wrapper = element('label', type === 'checkbox' ? '' : label);
      const input = element('input');
      input.type = type;
      if (autocomplete) input.autocomplete = autocomplete;
      wrapper.append(input);
      if (type === 'checkbox') wrapper.append(element('span', label));
      form.append(wrapper); inputs.push(input);
      return input;
    }
    const account = configured ? null : field('Tu contraseña de esta web', 'password', 'current-password');
    const current = configured ? field('Contraseña actual', 'password', 'current-password') : null;
    const next = field('Contraseña nueva', 'password', 'new-password');
    const hint = element('p', 'Mínimo 12 caracteres.', 'muted');
    hint.id = 'backup-passphrase-hint'; next.setAttribute('aria-describedby', hint.id);
    form.append(hint);
    const repeat = field('Repite la contraseña', 'password', 'new-password');
    const saved = field('He guardado esta contraseña fuera de Nova', 'checkbox');
    errorNode = errorParagraph(); form.append(errorNode);
    const submit = element('button', configured ? 'Cambiar contraseña' : 'Activar copias');
    submit.type = 'submit'; form.append(submit);
    form.addEventListener('submit', async event => {
      event.preventDefault();
      if (view.busy) return;
      lastAction = 'passphrase';
      await flow.setPassphrase({ current: current ? current.value : '', next: next.value,
        repeat: repeat.value, saved: saved.checked, account: account ? account.value : undefined });
      if (!view.error) { for (const input of inputs) { input.value = ''; input.checked = false; } }
    });
    formControls = { submit };
    return form;
  }
  function build(nextMode) {
    mode = nextMode; rowsKey = null; previousConfirming = null; errorNode = null; formControls = null;
    if (mode === 'loading') { page.replaceChildren(); return; }
    if (mode === 'error') {
      const section = card('Copias de seguridad', ''); errorNode = errorParagraph();
      section.append(errorNode, button('Reintentar', action('open', () => flow.open())));
      page.replaceChildren(section); return;
    }
    if (mode === 'setup') {
      const section = card('Copias de seguridad', 'Guardan la base de datos, las claves, los ajustes, la memoria y las conversaciones de Nova. Van cifradas con una contraseña: si la pierdes, nadie podrá recuperarlas.');
      section.append(makeForm(false), note()); page.replaceChildren(section); return;
    }
    const status = card('Copias de seguridad', '');
    lastNode = element('p'); alerts = element('div');
    const statusError = errorParagraph();
    runButton = button('Hacer copia ahora', action('run', () => flow.run()));
    status.append(lastNode, alerts, element('p', 'Cada día a partir de las 4:00. Se guardan los últimos 7 días.'), statusError, runButton, note());
    const savedCard = card('Copias guardadas', ''); rows = element('div');
    const deleteError = errorParagraph(); savedCard.append(rows, deleteError);
    const changeCard = card('', ''); const details = element('details', '', 'backup-change');
    details.append(element('summary', 'Cambiar contraseña'), makeForm(true), element('p', 'Las copias antiguas se abren con la contraseña que tenían cuando se hicieron.'));
    changeCard.append(details);
    page.replaceChildren(status, savedCard, changeCard);
    status.errorNode = statusError; rows.errorNode = deleteError;
    lastNode.status = status;
  }
  function updateRows(items) {
    const key = JSON.stringify([items, view.confirming, view.busy]);
    if (key === rowsKey) return;
    rowsKey = key;
    const nodes = []; let focusCancel = null;
    for (const item of items) {
      const row = element('div', '', 'backup-row'); const label = itemLabel(item, now());
      const link = element('a', 'Descargar', 'backup-download'); link.href = downloadHref(item.file); link.download = item.file;
      row.append(element('p', label.when.replace(/^(hoy|ayer)/, day => day[0].toUpperCase() + day.slice(1))), element('p', `${label.size} · ${label.kind}`), link);
      if (view.confirming === item.file && items.length > 1) {
        const confirm = button('Borrar', action('delete', () => flow.confirmDelete()));
        const cancel = button('Cancelar', () => flow.cancelDelete());
        confirm.disabled = cancel.disabled = !!view.busy;
        row.append(element('p', '¿Borrar esta copia?'), confirm, cancel);
        if (previousConfirming !== item.file) focusCancel = cancel;
      } else {
        const remove = button('Borrar', action('delete', () => flow.askDelete(item.file)));
        remove.className = 'secondary';
        remove.disabled = items.length === 1 || !!view.busy; row.append(remove);
        if (items.length === 1) row.append(element('p', 'No se puede borrar la única copia.'));
      }
      nodes.push(row);
    }
    rows.replaceChildren(...nodes); previousConfirming = view.confirming;
    if (focusCancel) focusCancel.focus();
  }
  function render(next) {
    view = next;
    const nextMode = !view.data ? (view.error ? 'error' : 'loading') : view.data.configured ? 'configured' : 'setup';
    if (mode !== nextMode) build(nextMode);
    const description = view.data?.configured ? describe(view.data, now()) : null;
    speech({ title: 'Copias', detail: view.error || view.message || (view.data ? (description?.last || 'Todavía no están activadas.') : 'Mirando las copias…') });
    if (errorNode) errorNode.textContent = view.error && (mode === 'error' || lastAction === 'passphrase') ? view.error : '';
    if (formControls) formControls.submit.disabled = !!view.busy;
    if (mode !== 'configured') return;
    lastNode.textContent = description.last;
    const messages = [];
    if (description.failure) { const failure = element('p', description.failure, 'backup-alert'); failure.setAttribute('role', 'alert'); messages.push(failure); }
    for (const warning of description.warnings) messages.push(element('p', warning));
    alerts.replaceChildren(...messages);
    lastNode.status.errorNode.textContent = view.error && lastAction === 'run' ? view.error : '';
    rows.errorNode.textContent = view.error && lastAction === 'delete' ? view.error : '';
    const running = view.data.running || view.busy === 'run';
    runButton.textContent = running ? 'Haciendo la copia…' : 'Hacer copia ahora';
    runButton.disabled = !!running;
    updateRows(view.data.items || []);
  }
  return { render };
}
