(() => {
function create({invoke}) {
  const el = id => document.getElementById(`settings-${id}`);
  const openButton = el('open'), dialog = el('dialog'), closeButton = el('close');
  const tabNames = ['general', 'brain', 'voice', 'skills', 'schedules', 'quiet', 'mail', 'mcp', 'secrets'];
  const tabs = tabNames.map(name => el(`tab-${name}`));
  const panels = tabNames.map(name => el(`panel-${name}`));
  const hasTabs = tabs.every(Boolean) && panels.every(Boolean);
  const sectionsToggle = el('sections-toggle'), sections = document.getElementById('settings-sections');
  const labels = ['General', 'Cerebro', 'Voz', 'Skills', 'Tareas', 'No molestar', 'Correo', 'MCP', 'Secretos'];
  function closeSections(focus = false) {
    if (!sectionsToggle || !sections) return;
    sections.classList.remove('open'); sectionsToggle.setAttribute('aria-expanded', 'false');
    if (focus) sectionsToggle.focus();
  }
  if (sectionsToggle && sections) {
    sectionsToggle.addEventListener('click', () => {
      const open = sectionsToggle.getAttribute('aria-expanded') !== 'true';
      sections.classList.toggle('open', open); sectionsToggle.setAttribute('aria-expanded', String(open));
    });
    document.addEventListener('pointerdown', event => {
      if (sectionsToggle.getAttribute('aria-expanded') === 'true' && !sections.contains(event.target) && !sectionsToggle.contains(event.target)) closeSections(true);
    });
  }
  let selectedTab = 'general';
  try { const saved = window.localStorage.getItem('nova-settings-tab'); if (tabNames.includes(saved)) selectedTab = saved; } catch (_) {}
  function selectTab(name, focus = false, load = true) {
    if (!hasTabs || !tabNames.includes(name)) return;
    if (selectedTab === 'secrets' && name !== 'secrets') { const value = document.getElementById('secret-value'); if (value) value.value = ''; if (window.secretsView) void window.secretsView.then(view => view.close()); }
    selectedTab = name;
    if (sectionsToggle) sectionsToggle.querySelector('span').textContent = `Secciones · ${labels[tabNames.indexOf(name)]}`;
    tabs.forEach((tab, index) => {
      const selected = tabNames[index] === name;
      tab.setAttribute('aria-selected', String(selected)); tab.tabIndex = selected ? 0 : -1;
      panels[index].hidden = !selected;
    });
    try { window.localStorage.setItem('nova-settings-tab', name); } catch (_) {}
    tabs[tabNames.indexOf(name)].scrollIntoView?.({block:'nearest', inline:'nearest'});
    if (focus) tabs[tabNames.indexOf(name)].focus();
    if (load && name === 'skills' && window.skillsView) void window.skillsView.then(view => view.open());
    if (load && name === 'schedules' && window.schedulesView) void window.schedulesView.then(view => view.open());
    if (load && name === 'quiet' && window.quietView) void window.quietView.then(view => view.open());
    if (load && name === 'mail' && window.emailView) void window.emailView.then(view => view.open());
    if (load && name === 'mcp' && window.mcpView) void window.mcpView.then(view => view.open());
    if (load && name === 'secrets' && window.secretsView) void window.secretsView.then(view => view.open());
  }
  if (hasTabs) {
    tabs.forEach((tab, index) => {
      tab.addEventListener('click', () => { selectTab(tabNames[index]); if (sectionsToggle?.getAttribute('aria-expanded') === 'true') closeSections(true); });
      tab.addEventListener('keydown', event => {
        let next = index;
        if (event.key === 'ArrowRight' || event.key === 'ArrowDown') next = (index + 1) % tabs.length;
        else if (event.key === 'ArrowLeft' || event.key === 'ArrowUp') next = (index + tabs.length - 1) % tabs.length;
        else if (event.key === 'Home') next = 0;
        else if (event.key === 'End') next = tabs.length - 1;
        else return;
        event.preventDefault(); selectTab(tabNames[next], true);
      });
    });
    selectTab(selectedTab, false, false);
  }
  const widget = el('widget'), voice = el('voice'), autostart = el('autostart'), status = el('status');
  const coreAlternative = el('core-alternative'), coreAlternativeSave = el('core-alternative-save');
  const alternativeError = document.createElement('span');
  alternativeError.id = 'settings-core-alternative-error';
  alternativeError.setAttribute('role', 'status');
  if (coreAlternative) coreAlternative.insertAdjacentElement('afterend', alternativeError);
  const dropdown = id => window.ComicDropdown.create(el(id));
  const input = dropdown('input'), output = dropdown('output'), refresh = el('refresh-devices');
  const toneButton = el('test-tone'), toneDiagnostic = el('tone-diagnostic');
  const microphoneButton = el('test-microphone'), microphoneDiagnostic = el('microphone-diagnostic');
  const DEFAULT_DEVICE = 'default';
  let devicesReady = false, deviceValues = {input: DEFAULT_DEVICE, output: DEFAULT_DEVICE}, deviceRevision = 0;
  let platformSettings = Promise.resolve(null);
  function fillDevices(control, names, selected, mobile) {
    control.replaceChildren();
    const add = (value, label) => { const option = document.createElement('option'); option.value = value; option.textContent = label; control.appendChild(option); };
    if (mobile) { add(DEFAULT_DEVICE, 'Predeterminado'); control.value = DEFAULT_DEVICE; return false; }
    add(DEFAULT_DEVICE, 'Predeterminado del sistema');
    names.forEach(name => { if (name !== DEFAULT_DEVICE) add(name, name); });
    const missing = selected && selected !== DEFAULT_DEVICE && !names.includes(selected);
    if (missing) add(selected, `${selected} (no disponible)`);
    control.value = selected || DEFAULT_DEVICE;
    return !!missing;
  }
  async function loadDevices() {
    const revision = ++deviceRevision;
    devicesReady = false; update();
    try {
      const [devices, settings] = await Promise.all([invoke('voice_devices'), platformSettings.catch(() => null)]);
      if (revision !== deviceRevision) return;
      if (!devices || !Array.isArray(devices.inputs) || !devices.inputs.every(name => typeof name === 'string') || !Array.isArray(devices.outputs) || !devices.outputs.every(name => typeof name === 'string') || ![devices.input, devices.output].every(name => name == null || typeof name === 'string') || ![devices.input_error, devices.output_error].every(error => error == null || typeof error === 'string') || typeof devices.missing_notice !== 'string') throw 'No se pudieron cargar los dispositivos de audio.';
      const mobile = settings?.platform === 'mobile';
      const missingInput = fillDevices(input, devices.inputs, devices.input, mobile);
      const missingOutput = fillDevices(output, devices.outputs, devices.output, mobile);
      deviceValues = {input: input.value, output: output.value}; devicesReady = true;
      const notices = [];
      if (devices.input_error) notices.push(`Micrófono: ${devices.input_error}`);
      if (devices.output_error) notices.push(`Altavoz: ${devices.output_error}`);
      if ((missingInput && !devices.input_error) || (missingOutput && !devices.output_error)) notices.push(devices.missing_notice);
      if (notices.length) errorMessage(notices.join(' '));
    } catch (error) { if (revision === deviceRevision) errorMessage(error); }
    finally { if (revision === deviceRevision) update(); }
  }
  async function changeDevice(control, kind) {
    if (busy || !devicesReady) return;
    const name = control.value, focused = document.activeElement === control.trigger;
    busy = true; update(); clearError();
    try { const args = {name: name === DEFAULT_DEVICE ? null : name}; if (kind === 'input') await invoke('settings_set_voice_input', args); else await invoke('settings_set_voice_output', args); deviceValues[kind] = name; }
    catch (error) { control.value = deviceValues[kind]; errorMessage(error); }
    finally { busy = false; update(); if (focused && !dialog.hidden) control.focus(); }
  }
  const brainModel = dropdown('brain-model'), brainLevel = dropdown('brain-level'), brainApply = el('brain-apply'), brainStatus = el('brain-status');
  let brainOptions = null, brainRevision = 0, brainBusy = false, brainDirty = false, brainAppliedPending = false;
  const brainKey = (provider, id) => provider && id ? JSON.stringify([provider, id]) : '';
  const selectionKey = selection => selection ? brainKey(selection.provider, selection.model) : '';
  function addBrainOption(value, label, group) { const option = document.createElement('option'); option.value = value; option.textContent = label; option.group = group; brainModel.appendChild(option); }
  function addBrainDefault(current = null) { addBrainOption('', current ? `Por defecto (usando ${current.provider} — ${current.model})` : 'Por defecto'); }
  function brainControls() { brainModel.disabled = brainBusy; brainLevel.disabled = brainBusy || !brainModel.value; brainApply.disabled = brainBusy; }
  function brainLevels(selected) {
    const model = brainOptions && brainOptions.models.find(item => brainKey(item.provider, item.id) === brainModel.value);
    const current = brainOptions && brainOptions.current;
    // These are the conservative levels accepted by the core whitelist for a different reasoning model.
    let levels = !brainModel.value ? ['off'] : !model ? (brainOptions?.levels || ['off']) : !model.reasoning ? ['off'] : selectionKey(current) === brainModel.value ? brainOptions.levels : ['off', 'minimal', 'low', 'medium', 'high'];
    if (brainModel.value && (!model || brainDirty) && selected && !levels.includes(selected)) levels = [...levels, selected];
    brainLevel.replaceChildren();
    levels.forEach(level => { const option = document.createElement('option'); option.value = option.textContent = level; brainLevel.appendChild(option); });
    brainLevel.value = levels.includes(selected) ? selected : 'off'; brainControls();
  }
  function renderBrain(options, selection = options.selected === undefined ? options.current : options.selected, changed = false) {
    brainOptions = options;
    brainModel.replaceChildren(); addBrainDefault(options.current);
    [...new Set(options.models.map(model => model.provider))].forEach(provider => {
      options.models.filter(model => model.provider === provider).forEach(model => addBrainOption(brainKey(model.provider, model.id), `${model.provider} — ${model.name}`, provider));
    });
    const selected = selectionKey(selection);
    if (selected && !options.models.some(model => brainKey(model.provider, model.id) === selected)) addBrainOption(selected, `${selection.provider} — ${selection.model} (no disponible)`);
    brainModel.value = selected; brainLevels(selection && selection.level);
    brainStatus.textContent = [changed ? 'El cerebro ha cambiado en otro cliente; tu selección pendiente se conserva.' : '', options.fallback ? `Alternativa: ${options.fallback}` : ''].filter(Boolean).join(' ');
  }
  function selectedBrain() {
    if (!brainModel.value) return null;
    const [provider, model] = JSON.parse(brainModel.value);
    return {provider, model, level: brainLevel.value};
  }
  async function loadBrain(preserveApplied = false) {
    const revision = ++brainRevision;
    try {
      const options = await invoke('brain_options_get');
      if (revision !== brainRevision) return;
      if (!options || !Array.isArray(options.models) || !Array.isArray(options.levels)) throw 'No se pudieron cargar los modelos.';
      const pending = brainDirty ? selectedBrain() : (options.selected === undefined ? options.current : options.selected);
      renderBrain(options, pending, brainDirty); brainAppliedPending = false;
    } catch (error) {
      if (revision !== brainRevision) return;
      if (preserveApplied) brainStatus.textContent += ' No se pudieron actualizar las opciones del cerebro.';
      else if (brainAppliedPending) brainStatus.textContent = 'No se pudieron actualizar las opciones del cerebro.';
      else {
        if (!brainOptions && !brainDirty) { brainModel.replaceChildren(); addBrainDefault(); brainModel.value = ''; brainLevels('off'); }
        brainStatus.textContent = String(error);
      }
    }
  }
  async function applyBrain() {
    if (brainBusy) return;
    const selection = selectedBrain() || {provider: '', model: '', level: 'off'};
    brainBusy = true; ++brainRevision; brainControls();
    try {
      const applied = await invoke('brain_model_set', selection) || selection;
      brainDirty = false; brainAppliedPending = false;
      if (brainOptions) renderBrain(brainOptions, applied.provider && applied.model ? applied : null);
      brainStatus.textContent = applied.provider && applied.model ? `Modelo aplicado: ${applied.provider} — ${applied.model}, ${applied.level}.` : 'Selección por defecto guardada.';
      await loadBrain(true);
    } catch (error) {
      const message = String(error);
      brainStatus.textContent = /brain (is busy|model change in progress|options did not respond)/i.test(message) ? 'El cerebro está ocupado. Inténtalo de nuevo en un momento.' : message;
    }
    finally { brainBusy = false; brainControls(); }
  }
  function brainModelChanged() { if (!brainBusy) void loadBrain(); }
  const location = el('location'), locationSave = el('location-save'), locationError = el('location-error');
  let locationValue = '', locationReady = false, locationRevision = 0, locationEditRevision = 0, locationDirty = false;
  function locationChanged(value) {
    if (typeof value !== 'string' || !location) return;
    locationRevision++; locationValue = value; locationReady = true;
    if (!locationDirty) location.value = value;
    update();
  }
  async function saveLocation() {
    if (busy || !locationReady) return;
    const value = location.value, revision = locationRevision, editRevision = locationEditRevision;
    busy = true; update(); locationError.textContent = '';
    try {
      const saved = await invoke('location_set', {location: value});
      if (revision === locationRevision) locationValue = saved;
      if (editRevision === locationEditRevision) {
        locationDirty = false;
        location.value = locationValue;
      } else locationDirty = location.value !== locationValue;
      locationError.textContent = saved ? 'Ubicación guardada.' : 'Ubicación borrada.';
    } catch (_) { locationError.textContent = 'No se pudo guardar la ubicación. Inténtalo de nuevo.'; }
    finally { busy = false; update(); }
  }
  const zoneSelect = el('time-zone'), zoneStatus = el('time-zone-status'), zoneError = el('time-zone-error');
  let zoneValue = null, zoneRevision = 0, zoneBusy = false;
  function renderZone(value) {
    if (!zoneSelect) return;
    zoneRevision++; zoneValue = value;
    const names = typeof Intl.supportedValuesOf === 'function' ? Intl.supportedValuesOf('timeZone') : [];
    for (const name of [value.setting, value.effective]) if (name !== 'auto' && !names.includes(name)) names.push(name);
    names.sort(); zoneSelect.replaceChildren();
    const automatic = document.createElement('option'); automatic.value = 'auto'; automatic.textContent = 'Automática'; zoneSelect.appendChild(automatic);
    let group, previous;
    for (const name of names) {
      const continent = name.split('/')[0];
      if (continent !== previous) { group = document.createElement('optgroup'); group.label = continent; zoneSelect.appendChild(group); previous = continent; }
      const option = document.createElement('option'); option.value = name; option.textContent = name.replaceAll('_', ' '); group.appendChild(option);
    }
    zoneSelect.value = value.setting;
    const reason = {location:'por tu ubicación', server:'por el servidor', manual:'elegida por ti', default:'por defecto'}[value.source];
    zoneStatus.textContent = `Ahora: ${value.effective.replaceAll('_', ' ')}, ${reason}`;
    zoneError.textContent = ''; zoneSelect.disabled = zoneBusy;
  }
  if (zoneSelect && window.TimeZone) {
    window.TimeZone.subscribe(renderZone);
    if (window.TimeZone.snapshot()) renderZone(window.TimeZone.snapshot());
    zoneSelect.addEventListener('change', async () => {
      if (zoneBusy || !zoneValue) return;
      const before = zoneRevision, setting = zoneSelect.value;
      zoneBusy = true; zoneSelect.disabled = true; zoneError.textContent = '';
      try {
        const saved = await invoke('time_zone_set', {setting});
        if (before === zoneRevision && !window.TimeZone.update(saved)) {
          zoneSelect.value = zoneValue.setting;
          zoneError.textContent = 'Este dispositivo no reconoce esa zona horaria.';
        }
      }
      catch (_) { zoneSelect.value = zoneValue.setting; zoneError.textContent = 'No se pudo guardar la zona horaria. Inténtalo de nuevo.'; }
      finally { zoneBusy = false; zoneSelect.disabled = !zoneValue; }
    });
  }
  const gentleman = el('persona-gentleman'), neutral = el('persona-neutral'), personaError = el('persona-error');
  const radios = [gentleman, neutral];
  let personaValue = null, personaReady = false, personaRevision = 0;
  function selectPersona(mode) { gentleman.checked = mode === 'gentleman'; neutral.checked = mode === 'neutral'; }
  function personaChanged(mode) {
    if (mode !== 'gentleman' && mode !== 'neutral') return;
    personaRevision++; personaValue = mode; personaReady = true; selectPersona(mode); update();
  }
  const autostartError = document.createElement('span');
  autostartError.id = 'settings-autostart-error';
  autostartError.setAttribute('role', 'status');
  autostart.insertAdjacentElement('afterend', autostartError);
  let busy = false, returnFocus = null, widgetValue = false, autostartValue = false;
  let widgetReady = false, autostartReady = false, voiceReady = false, voiceValue = false, voiceRevision = 0, voiceNotice = '';
  function update() { widget.disabled = busy || !widgetReady; voice.disabled = busy || !voiceReady; autostart.disabled = busy || !autostartReady; input.disabled = output.disabled = busy || !devicesReady; refresh.disabled = busy; if (coreAlternative) coreAlternative.disabled = busy; if (coreAlternativeSave) coreAlternativeSave.disabled = busy; radios.forEach(radio => { radio.disabled = busy || !personaReady; }); if (location) location.disabled = busy || !locationReady; if (locationSave) locationSave.disabled = busy || !locationReady; }
  function errorMessage(error) { status.textContent = String(error); status.dataset.state = 'error'; }
  function clearError() { status.textContent = ''; status.dataset.state = ''; }
  async function open(loadTab = true) {
    if (!dialog.hidden || busy) return;
    returnFocus = document.activeElement || openButton;
    dialog.hidden = false; closeButton.focus(); selectTab(selectedTab, false, loadTab); widgetReady = autostartReady = voiceReady = false; busy = true; update(); clearError();
    const desktopRows = ['widget-row', 'autostart-row'].map(el).filter(Boolean);
    desktopRows.forEach(row => { row.hidden = true; });
    if (voiceNotice) errorMessage(voiceNotice);
    autostartError.textContent = ''; personaError.textContent = ''; personaReady = false; update();
    const revision = personaRevision, voiceLoadRevision = voiceRevision;
    if (location) {
      locationReady = false; locationDirty = false; locationError.textContent = ''; update();
      const locationLoadRevision = locationRevision;
      Promise.resolve(invoke('location_get')).then(value => {
        if (locationLoadRevision === locationRevision) { if (typeof value !== 'string') throw new Error('invalid location'); locationChanged(value); }
      }).catch(() => { if (locationLoadRevision === locationRevision) { locationError.textContent = 'No se pudo cargar la ubicación.'; update(); } });
    }
    if (zoneSelect && !zoneValue) {
      const before = zoneRevision;
      Promise.resolve(invoke('time_zone_get')).then(value => { if (before === zoneRevision && !window.TimeZone?.update(value)) throw new Error('invalid time zone'); }).catch(error => {
        if (before !== zoneRevision) return;
        const unsupported = /unknown command|command \S+ not found|not supported|unsupported|no such method|actualiza/i.test(String(error?.message || error));
        zoneStatus.textContent = unsupported ? 'Actualiza Nova para elegir la zona horaria' : 'No se pudo leer la zona horaria.';
      });
    }
    platformSettings = invoke('settings_get');
    loadDevices();
    loadBrain();
    invoke('persona_get').then(mode => {
      if (revision === personaRevision) personaChanged(mode);
    }).catch(() => {
      if (revision === personaRevision) personaError.textContent = 'No se pudo cargar la personalidad.';
    });
    try {
      const value = await platformSettings;
      if (coreAlternative) coreAlternative.value = value.core_alternative || '';
      alternativeError.textContent = value.alternative_error || '';
      const desktop = value.platform !== 'mobile';
      desktopRows.forEach(row => { row.hidden = !desktop; });
      widget.checked = widgetValue = value.widget; widgetReady = desktop;
      if (voiceLoadRevision === voiceRevision) voice.checked = voiceValue = !!value.voice;
      voiceReady = true;
      if (value.autostart.error) autostartError.textContent = value.autostart.error;
      else {
        autostart.checked = autostartValue = value.autostart.state === 'enabled';
        autostartReady = desktop;
        if (value.autostart.state === 'mismatch') autostartError.textContent = 'Apunta a otra copia de Nova';
      }
    } catch (error) { errorMessage(error); }
    finally { busy = false; update(); }
  }
  function close() {
    if (busy) return;
    const secretValue = document.getElementById('secret-value'); if (secretValue) secretValue.value = '';
    if (window.secretsView) void window.secretsView.then(view => view.close());
    [input, output, brainModel, brainLevel].forEach(control => control.close());
    closeSections(); dialog.hidden = true;
    if (returnFocus && returnFocus.focus) returnFocus.focus();
  }
  async function change(control, name) {
    if (busy || (name === 'widget' ? !widgetReady : name === 'voice' ? !voiceReady : !autostartReady)) return;
    const enabled = control.checked, focused = document.activeElement === control, voiceRevisionAtStart = voiceRevision;
    busy = true; update(); clearError();
    if (name === 'voice') voiceNotice = '';
    try {
      if (name === 'widget') { await invoke('settings_set_widget', {enabled}); widgetValue = enabled; }
      else if (name === 'voice') { await invoke('settings_set_voice', {enabled}); if (voiceRevisionAtStart === voiceRevision) voiceValue = enabled; }
      else { await invoke('settings_set_autostart', {enabled}); autostartValue = enabled; autostartError.textContent = ''; }
    } catch (error) {
      if (name === 'voice' && String(error) === 'No se pudo aplicar ahora; se aplicará al reconectar.') {
        if (voiceRevisionAtStart === voiceRevision) voice.checked = voiceValue = enabled;
        voiceNotice = String(error);
      } else {
        control.checked = name === 'widget' ? widgetValue : name === 'voice' ? voiceValue : autostartValue;
      }
      errorMessage(error);
    } finally { busy = false; update(); if (focused && !dialog.hidden) control.focus(); }
  }
  async function changePersona(mode, control) {
    if (busy || !personaReady) return;
    const focused = document.activeElement === control, revision = personaRevision;
    busy = true; update(); personaError.textContent = '';
    try {
      const saved = await invoke('persona_set', {persona: mode});
      if (revision === personaRevision) personaChanged(saved || mode);
    } catch (_) {
      if (revision === personaRevision) {
        selectPersona(personaValue);
        personaError.textContent = 'No se pudo cambiar la personalidad. Inténtalo de nuevo.';
      }
    } finally { busy = false; update(); if (focused && !dialog.hidden) control.focus(); }
  }
  async function saveCoreAlternative() {
    if (busy || !coreAlternative) return;
    busy = true; update(); clearError();
    try {
      await invoke('settings_set_core_alternative', {address: coreAlternative.value.trim()});
      alternativeError.textContent = '';
      status.textContent = 'Dirección guardada. Reinicia la aplicación para aplicarla.';
    } catch (error) { errorMessage(error); }
    finally { busy = false; update(); }
  }
  if (microphoneButton) microphoneButton.addEventListener('click', async () => {
    if (busy) return;
    busy = true; microphoneButton.disabled = true; update();
    microphoneDiagnostic.textContent = 'Probando micrófono durante 2 segundos…';
    try {
      const d = await invoke('voice_test_microphone');
      microphoneDiagnostic.textContent = `Dispositivo: ${d.input_device ?? '—'} · Frecuencia: ${d.sample_rate ?? '—'} Hz · Canales: ${d.channels ?? '—'} · Formato: ${d.sample_format ?? '—'} · Pico: ${d.peak ?? '—'} · Resultado: ${d.result}`;
    } catch (error) { microphoneDiagnostic.textContent = `Error: ${String(error)}`; }
    finally { busy = false; microphoneButton.disabled = false; update(); }
  });
  if (toneButton) toneButton.addEventListener('click', async () => {
    if (busy) return;
    busy = true; toneButton.disabled = true; update();
    toneDiagnostic.textContent = 'Probando sonido…';
    try {
      const d = await invoke('voice_test_tone');
      toneDiagnostic.textContent = `Plataforma: ${d.platform} · Dispositivo: ${d.output_device ?? '—'} · Frecuencia: ${d.sample_rate ?? '—'} Hz · Canales: ${d.channels ?? '—'} · Formato: ${d.sample_format ?? '—'} · Sesión: ${d.session ?? '—'} · Primer sonido: ${d.first_output_ms ?? '—'} ms · Prefill: ${d.prefill_ms ?? '—'} ms · Resultado: ${d.result}`;
    } catch (error) { toneDiagnostic.textContent = `Error: ${String(error)}`; }
    finally { busy = false; toneButton.disabled = false; update(); }
  });
  if (location) {
    location.addEventListener('input', () => { locationEditRevision++; locationDirty = location.value !== locationValue; locationError.textContent = ''; });
    location.addEventListener('keydown', event => { if (event.key === 'Enter') { event.preventDefault(); return saveLocation(); } });
    locationSave.addEventListener('click', saveLocation);
  }
  if (coreAlternativeSave) coreAlternativeSave.addEventListener('click', saveCoreAlternative);
  openButton.addEventListener('click', open);
  closeButton.addEventListener('click', close);
  widget.addEventListener('change', () => change(widget, 'widget'));
  voice.addEventListener('change', () => change(voice, 'voice'));
  autostart.addEventListener('change', () => change(autostart, 'autostart'));
  input.addEventListener('change', () => changeDevice(input, 'input'));
  output.addEventListener('change', () => changeDevice(output, 'output'));
  refresh.addEventListener('click', loadDevices);
  brainModel.addEventListener('change', () => { brainDirty = true; brainAppliedPending = false; brainLevels('off'); });
  brainLevel.addEventListener('change', () => { brainDirty = true; brainAppliedPending = false; });
  brainApply.addEventListener('click', applyBrain);
  gentleman.addEventListener('change', () => changePersona('gentleman', gentleman));
  neutral.addEventListener('change', () => changePersona('neutral', neutral));
  document.addEventListener('keydown', event => {
    if (dialog.hidden) return;
    if (event.key === 'Escape') { event.preventDefault(); if (sectionsToggle?.getAttribute('aria-expanded') === 'true') closeSections(true); else close(); return; }
    if (event.key !== 'Tab') return;
    const focusable = hasTabs ? Array.from(dialog.querySelectorAll('button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled]), [tabindex="0"]')).filter(item => !item.closest('[hidden]') && item.tabIndex !== -1 && item.getClientRects().length) : [closeButton, coreAlternative, coreAlternativeSave, widget, voice, input.trigger, output.trigger, refresh, toneButton, microphoneButton, autostart, ...radios, brainModel.trigger, brainLevel.trigger, brainApply].filter(item => item && !item.disabled && !item.hidden);
    const pos = focusable.indexOf(document.activeElement);
    if (event.shiftKey && pos <= 0) { event.preventDefault(); focusable[focusable.length - 1].focus(); }
    else if (!event.shiftKey && (pos < 0 || pos === focusable.length - 1)) { event.preventDefault(); focusable[0].focus(); }
  });
  async function openTab(name) { selectTab(name, false, false); await open(false); }
  return {open, openTab, personaChanged, locationChanged, brainModelChanged, widgetChanged(enabled) { widget.checked = widgetValue = enabled; }, voiceRejected(message) { voiceRevision++; voice.checked = voiceValue = false; voiceNotice = message; errorMessage(message); }};
}
window.Settings = {create};
})();
