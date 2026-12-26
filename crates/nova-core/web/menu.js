export function closeMenuOnEscape(event, menu, trigger, buttons) {
  if (event.key !== 'Escape' || menu.hidden) return;
  menu.hidden = true;
  for (const button of buttons) button.setAttribute('aria-expanded', 'false');
  trigger?.focus();
}
