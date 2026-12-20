(() => {
'use strict';
function create(trigger) {
  const list = document.createElement('div');
  list.id = `${trigger.id}-list`; list.className = 'comic-dropdown-list';
  const label = trigger.getAttribute('aria-label') || 'Opciones';
  list.setAttribute('role', 'listbox'); list.setAttribute('aria-label', label);
  trigger.insertAdjacentElement('afterend', list);
  trigger.setAttribute('role', 'combobox'); trigger.setAttribute('aria-haspopup', 'listbox'); trigger.setAttribute('aria-controls', list.id);
  let items = [], nodes = [], value = '', active = 0, opened = false, typed = '', lastTyped = 0;
  const listeners = [];
  function sync() {
    const selected = items.find(item => item.value === value);
    trigger.textContent = selected ? selected.textContent : 'Seleccionar';
    trigger.setAttribute('aria-label', `${label}: ${trigger.textContent}`);
    trigger.setAttribute('aria-expanded', String(opened)); list.hidden = !opened;
    nodes.forEach((node, i) => { node.setAttribute('aria-selected', String(items[i].value === value)); node.className = i === active && opened ? 'comic-dropdown-option active' : 'comic-dropdown-option'; });
    if (opened && nodes[active]) { trigger.setAttribute('aria-activedescendant', nodes[active].id); nodes[active].scrollIntoView({block:'nearest'}); }
    else trigger.removeAttribute('aria-activedescendant');
  }
  function render() {
    list.replaceChildren(); nodes = []; let group = null, container = list;
    items.forEach((item, index) => {
      if (item.group !== group) {
        group = item.group; container = list;
        if (group) { container = document.createElement('div'); container.setAttribute('role', 'group'); container.setAttribute('aria-label', group); const heading = document.createElement('div'); heading.className = 'comic-dropdown-group'; heading.setAttribute('aria-hidden', 'true'); heading.textContent = group; container.appendChild(heading); list.appendChild(container); }
      }
      const node = document.createElement('div'); node.id = `${list.id}-option-${index}`; node.setAttribute('role', 'option'); node.textContent = item.textContent;
      node.addEventListener('click', () => choose(index)); container.appendChild(node); nodes.push(node);
    });
    active = Math.max(0, items.findIndex(item => item.value === value)); sync();
  }
  function open() { if (trigger.disabled || !items.length) return; opened = true; active = Math.max(0, items.findIndex(item => item.value === value)); typed = ''; sync(); }
  function close(focus = false) { if (!opened) return; opened = false; typed = ''; sync(); if (focus && !trigger.disabled) trigger.focus(); }
  function choose(index) { if (!items[index] || trigger.disabled) return; const changed = value !== items[index].value; value = items[index].value; close(true); sync(); if (changed) listeners.forEach(fn => fn()); }
  trigger.addEventListener('click', () => { if (opened) close(true); else open(); });
  trigger.addEventListener('keydown', event => {
    if (trigger.disabled) return;
    if (event.key === 'Escape' && opened) { event.preventDefault(); event.stopPropagation(); close(true); return; }
    if (event.key === 'Tab') { close(); return; }
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault(); if (!opened) open(); else { active = Math.max(0, Math.min(items.length - 1, active + (event.key === 'ArrowDown' ? 1 : -1))); sync(); } return;
    }
    if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); if (opened) choose(active); else open(); return; }
    if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
      event.preventDefault(); if (!opened) open(); const now = Date.now(); typed = (now - lastTyped > 700 ? '' : typed) + event.key.toLocaleLowerCase(); lastTyped = now;
      let index = items.findIndex(item => item.textContent.toLocaleLowerCase().startsWith(typed));
      if (index < 0 && typed.length > 1) { typed = event.key.toLocaleLowerCase(); index = items.findIndex(item => item.textContent.toLocaleLowerCase().startsWith(typed)); }
      if (index >= 0) { active = index; sync(); }
    }
  });
  document.addEventListener('pointerdown', event => { if (opened && event.target !== trigger && !list.contains(event.target)) close(true); });
  const control = {
    trigger, get children() { return items; },
    get value() { return value; }, set value(next) { value = next; sync(); },
    get disabled() { return trigger.disabled; }, set disabled(next) { trigger.disabled = next; if (next) close(); },
    get hidden() { return trigger.hidden; },
    appendChild(item) { items.push(item); render(); }, replaceChildren() { items = []; render(); },
    addEventListener(type, fn) { if (type === 'change') listeners.push(fn); },
    focus() { trigger.focus(); }, close() { close(); }
  };
  sync(); return control;
}
window.ComicDropdown = {create};
})();
