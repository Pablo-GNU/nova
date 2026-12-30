(function (root, factory) {
  const api = factory();
  if (typeof module === 'object' && module.exports) module.exports = api;
  if (root) root.QuestionCard = api;
})(typeof window === 'undefined' ? null : window, function () {
  'use strict';
  function create(doc, {onSubmit, onError, frame = true} = {}) {
    const node = doc.createElement('section'); node.className = 'question-card' + (frame === false ? ' question-card-plain' : '');
    let ask = null, selected = [], text = '', open = false, busy = false, error = '', sections = [];
    const elements = {section:()=>doc.createElement('section'), div:()=>doc.createElement('div'), span:()=>doc.createElement('span'), h3:()=>doc.createElement('h3'), p:()=>doc.createElement('p'), button:()=>doc.createElement('button'), strong:()=>doc.createElement('strong'), small:()=>doc.createElement('small'), label:()=>doc.createElement('label'), input:()=>doc.createElement('input')};
    function el(tag, cls, content) { const n = elements[tag](); if (tag === 'input') { for (const [name,value] of Object.entries({autocomplete:'off',autocorrect:'off',autocapitalize:'off',spellcheck:'false'})) n.setAttribute(name,value); } if (cls) n.className = cls; if (content !== undefined) n.textContent = content; return n; }
    function send(values, value, following) {
      if (busy || !ask || ask.answered) return;
      busy = true; error = ''; render();
      try {
        const payload = {values, value}; if (following) payload.following = following;
        const result = onSubmit && onSubmit(payload);
        if (result && typeof result.catch === 'function') result.catch(fail);
      } catch (e) { fail(e); }
    }
    function fail(e) { setError(e && e.message ? e.message : String(e)); if (onError) onError(e); }
    function setError(message) { error = message || ''; busy = false; render(); }
    function renderGroup(focus) {
      const entries = [{options:ask.options || [],question:ask.question}, ...ask.question.following];
      const answers = entries.map(({options,question:q}, i) => {
        const state = sections[i], values = options.filter((_,j)=>state.selected[j]);
        const all = q.multi && options.length > 0 && values.length === options.length;
        return {values, value: all ? '' : (q.multi ? state.text.trim() : state.text)};
      });
      const complete = answers.map(a=>a.values.length > 0 || !!a.value.trim());
      entries.forEach(({options,question:q},i)=>{
        const state = sections[i], section = el('section','question-card-section'); node.append(section);
        const head = el('div','question-card-head'); head.append(el('span','question-card-number',String(i+1)));
        if (q.header) head.append(el('span','question-card-header',q.header));
        section.append(head,el('h3','question-card-title',q.text || (i === 0 ? ask.title : '') || ''));
        if (ask.answered) {
          const answer = i === 0 ? ask.answered : (ask.answered.following || [])[i-1] || {};
          section.append(el('p','question-card-summary',`Has respondido: ${(answer.values || []).join(', ')}`));
          if (answer.text || answer.value) section.append(el('p','question-card-summary',answer.text || answer.value));
          return;
        }
        section.append(el('span','question-card-chip',q.multi ? 'Puedes elegir varias' : 'Elige una'));
        const list = el('div','question-card-options'); section.append(list);
        if (!q.multi) list.setAttribute('role','radiogroup');
        const buttons = [];
        options.forEach((label,j)=>{
          const b = el('button','question-card-option'); b.type='button'; b.disabled=busy;
          b.setAttribute('role',q.multi ? 'checkbox' : 'radio'); b.setAttribute('aria-checked',String(!!state.selected[j]));
          if (!q.multi) b.tabIndex = state.selected[j] || (!state.selected.some(Boolean) && j === 0) ? 0 : -1;
          const tick = el('span','question-card-tick',state.selected[j] ? '✓' : ''); tick.setAttribute('aria-hidden','true'); b.append(tick);
          const copy = el('span','question-card-option-copy'); copy.append(el('strong','question-card-label',label));
          if (q.descriptions && q.descriptions[j]) copy.append(el('small','question-card-description',q.descriptions[j]));
          b.append(copy); list.append(b); buttons.push(b);
          function choose() { if (busy) return; if (q.multi) state.selected[j]=!state.selected[j]; else { state.selected=options.map((_,k)=>k===j); state.text=''; state.open=false; } render({section:i,button:j}); }
          b.addEventListener('click',choose);
          if (!q.multi) b.addEventListener('keydown',e=>{
            if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); choose(); }
            else if (['ArrowRight','ArrowDown','ArrowLeft','ArrowUp'].includes(e.key)) { e.preventDefault(); const next=(j + (e.key === 'ArrowRight' || e.key === 'ArrowDown' ? 1 : -1) + options.length)%options.length; state.selected=options.map((_,k)=>k===next); state.text=''; state.open=false; render({section:i,button:next}); }
          });
        });
        if (q.free_text) {
          const b=el('button','question-card-option question-card-other'); b.type='button'; b.disabled=busy;
          b.append(el('strong','question-card-label',q.multi ? 'Añadir otra respuesta' : 'Otra respuesta…'));
          b.addEventListener('click',()=>{ if (busy) return; state.open=true; if (!q.multi) state.selected=options.map(()=>false); render({section:i,input:true}); }); list.append(b);
          if (state.open) {
            const wrap=el('label','question-card-custom'); wrap.append(el('span','question-card-custom-label','Tu respuesta'));
            const input=el('input','question-card-input'); input.type='text'; input.value=state.text; input.setAttribute('aria-label','Tu respuesta');
            input.disabled=busy || (q.multi && options.length > 0 && answers[i].values.length === options.length);
            input.addEventListener('input',()=>{ state.text=input.value; const count=entries.reduce((n,entry,k)=>n+Number(sections[k].selected.some(Boolean) || !!sections[k].text.trim()),0); counter.textContent=`${count} de ${entries.length} contestadas`; submit.disabled=busy || count!==entries.length; });
            input.addEventListener('keydown',e=>{ if (e.key === 'Enter') { e.preventDefault(); submitAnswer(); } });
            wrap.append(input); section.append(wrap);
            if (input.disabled && !busy) section.append(el('p','question-card-hint','Con todas marcadas no se puede añadir texto.'));
            if (focus && focus.section===i && focus.input && !input.disabled) input.focus();
          }
        }
        if (focus && focus.section===i && focus.button != null && buttons[focus.button]) buttons[focus.button].focus();
      });
      if (ask.answered) return;
      const footer=el('div','question-card-footer'); node.append(footer);
      const counter=el('span','question-card-counter',`${complete.filter(Boolean).length} de ${entries.length} contestadas`); footer.append(counter);
      const submit=el('button','question-card-submit','Responder'); submit.type='button'; submit.disabled=busy || complete.some(x=>!x); submit.addEventListener('click',submitAnswer); footer.append(submit);
      if (busy) node.append(el('p','question-card-status','Enviando…'));
      if (error) { const line=el('p','question-card-error',error); line.setAttribute('role','alert'); node.append(line); }
      function submitAnswer() {
        if (busy || submit.disabled) return;
        const current=entries.map(({options,question:q},i)=>{ const state=sections[i], values=options.filter((_,j)=>state.selected[j]); return {values,value:q.multi && options.length > 0 && values.length===options.length ? '' : (q.multi ? state.text.trim() : state.text)}; });
        send(current[0].values,current[0].value,current.slice(1));
      }
    }
    function render(focusIndex) {
      node.replaceChildren(); if (!ask) return;
      if (ask.question && Array.isArray(ask.question.following) && ask.question.following.length) { renderGroup(focusIndex); return; }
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
        row(q.multi ? 'Añadir otra respuesta' : 'Otra respuesta…',null,()=>{ open = true; const field = render(); if (field && !field.disabled) field.focus(); },false,false).className += ' question-card-other';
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
      if (!ask || ask.key !== next.key) { selected = (next.options || []).map((_,i)=>!!(next.question && next.question.checked && next.question.checked[i])); text = ''; open = false; busy = false; error = ''; sections = [{options:next.options || [],question:next.question || {}}, ...((next.question && Array.isArray(next.question.following)) ? next.question.following : [])].map(({options,question:q})=>({selected:(options || []).map((_,i)=>!!(q.checked && q.checked[i])),text:'',open:false})); }
      else selected = (next.options || []).map((_,i)=>!!selected[i]);
      ask = next; render();
    }
    function setBusy(value) { busy = !!value; render(); }
    return {node,update,setBusy,setError};
  }
  return {create};
});
