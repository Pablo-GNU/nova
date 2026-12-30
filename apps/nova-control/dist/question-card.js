(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.QuestionCard = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function create(doc, {onSubmit, onError} = {}) {
    const node = doc.createElement('section'); node.className = 'question-card';
    let ask = null, selected = [], text = '', open = false, busy = false, error = '';
    function el(tag, cls, content) { const n = doc.createElement(tag); if (cls) n.className = cls; if (content !== undefined) n.textContent = content; return n; }
    function send(values, value) {
      if (busy || !ask || ask.answered) return;
      busy = true; error = ''; render();
      try {
        const result = onSubmit && onSubmit({values, value});
        if (result && typeof result.catch === 'function') result.catch(fail);
      } catch (e) { fail(e); }
    }
    function fail(e) { setError(e && e.message ? e.message : String(e)); if (onError) onError(e); }
    function setError(message) { error = message || ''; busy = false; render(); }
    function render(focusIndex) {
      node.replaceChildren(); if (!ask) return;
      const q = ask.question, options = ask.options || [];
      const head = el('div','question-card-head');
      if (q && q.header) head.append(el('span','question-card-header',q.header));
      if (q && q.position != null && q.total != null) head.append(el('span','question-card-number',`${q.position} de ${q.total}`));
      node.append(head,el('h3','question-card-title',(q && q.text) || ask.title || ''));
      if (ask.answered) {
        node.append(el('p','question-card-summary',`Has respondido: ${(ask.answered.values || []).join(', ')}`));
        if (ask.answered.text) node.append(el('p','question-card-summary',ask.answered.text));
        return;
      }
      if (q) node.append(el('span','question-card-chip',q.multi ? 'Puedes elegir varias' : 'Elige una'));
      const list = el('div','question-card-options'); node.append(list);
      const buttons = [];
      function row(label, desc, handler, checkbox, checked) {
        const b = el('button','question-card-option'); b.type = 'button'; b.disabled = busy;
        if (checkbox) { b.setAttribute('role','checkbox'); b.setAttribute('aria-checked',String(checked)); const tick = el('span','question-card-tick',checked ? '✓' : ''); tick.setAttribute('aria-hidden','true'); b.append(tick); }
        const copy = el('span','question-card-option-copy'); copy.append(el('strong','question-card-label',label));
        if (desc) copy.append(el('small','question-card-description',desc));
        b.append(copy); b.addEventListener('click',()=>{ if (!busy && !b.disabled) handler(); }); list.append(b); buttons.push(b); return b;
      }
      options.forEach((label,i)=>row(label,q && q.descriptions && q.descriptions[i],()=>{
        if (q && q.multi) { selected[i] = !selected[i]; render(i); }
        else send(q ? [label] : null,q ? '' : label);
      },!!(q && q.multi),!!selected[i]));
      let input, submit, hint;
      if (q && q.free_text) {
        row(q.multi ? 'Añadir otra respuesta' : 'Otra respuesta…',null,()=>{ open = true; const field = render(); if (field && !field.disabled) field.focus(); },false,false);
        if (open) {
          const wrap = el('label','question-card-custom'); wrap.append(el('span','question-card-custom-label','Tu respuesta'));
          input = el('input','question-card-input'); input.type = 'text'; input.value = text; input.setAttribute('aria-label','Tu respuesta');
          input.addEventListener('input',()=>{ text = input.value; sync(); });
          input.addEventListener('keydown',e=>{ if (e.key === 'Enter') { e.preventDefault(); submitAnswer(); } });
          wrap.append(input); node.append(wrap);
          hint = el('p','question-card-hint'); node.append(hint);
        }
      }
      if (q && (q.multi || open)) {
        submit = el('button','question-card-submit'); submit.type = 'button'; submit.addEventListener('click',submitAnswer); node.append(submit);
      }
      if (busy) node.append(el('p','question-card-status','Enviando…'));
      if (error) { const line = el('p','question-card-error',error); line.setAttribute('role','alert'); node.append(line); }
      function allSelected() { return options.length > 0 && selected.filter(Boolean).length === options.length; }
      function sync() {
        const count = selected.filter(Boolean).length, blocked = q && q.multi && allSelected();
        if (input) input.disabled = busy || blocked;
        if (hint) hint.textContent = blocked ? 'Con todas marcadas no se puede añadir texto.' : '';
        if (submit) { submit.textContent = q.multi ? (count ? `Responder · ${count}` : 'Responder') : 'Enviar'; submit.disabled = busy || (q.multi ? !count && !text.trim() : !text.trim()); }
      }
      function submitAnswer() {
        if (busy || !submit || submit.disabled) return;
        if (q.multi) send(options.filter((_,i)=>selected[i]),allSelected() ? '' : text.trim());
        else send([],text);
      }
      sync();
      if (focusIndex != null && buttons[focusIndex]) buttons[focusIndex].focus();
      return input;
    }
    function update(next) {
      if (!ask || ask.key !== next.key) { selected = (next.options || []).map((_,i)=>!!(next.question && next.question.checked && next.question.checked[i])); text = ''; open = false; busy = false; error = ''; }
      else selected = (next.options || []).map((_,i)=>!!selected[i]);
      ask = next; render();
    }
    function setBusy(value) { busy = !!value; render(); }
    return {node,update,setBusy,setError};
  }
  return {create};
});
