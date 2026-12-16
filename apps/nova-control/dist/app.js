const glyphs={A:['01110','10001','10001','11111','10001','10001','10001'],B:['11110','10001','10001','11110','10001','10001','11110'],C:['01111','10000','10000','10000','10000','10000','01111'],D:['11110','10001','10001','10001','10001','10001','11110'],E:['11111','10000','10000','11110','10000','10000','11111'],F:['11111','10000','10000','11110','10000','10000','10000'],G:['01111','10000','10000','10111','10001','10001','01111'],H:['10001','10001','10001','11111','10001','10001','10001'],I:['11111','00100','00100','00100','00100','00100','11111'],J:['00111','00010','00010','00010','10010','10010','01100'],K:['10001','10010','10100','11000','10100','10010','10001'],L:['10000','10000','10000','10000','10000','10000','11111'],M:['10001','11011','10101','10101','10001','10001','10001'],N:['10001','11001','10101','10011','10001','10001','10001'],O:['01110','10001','10001','10001','10001','10001','01110'],P:['11110','10001','10001','11110','10000','10000','10000'],Q:['01110','10001','10001','10001','10101','10010','01101'],R:['11110','10001','10001','11110','10100','10010','10001'],S:['01111','10000','10000','01110','00001','00001','11110'],T:['11111','00100','00100','00100','00100','00100','00100'],U:['10001','10001','10001','10001','10001','10001','01110'],V:['10001','10001','10001','10001','10001','01010','00100'],W:['10001','10001','10001','10101','10101','10101','01010'],X:['10001','10001','01010','00100','01010','10001','10001'],Y:['10001','10001','01010','00100','00100','00100','00100'],Z:['11111','00001','00010','00100','01000','10000','11111'],'0':['01110','10001','10011','10101','11001','10001','01110'],'1':['00100','01100','00100','00100','00100','00100','01110'],'2':['01110','10001','00001','00010','00100','01000','11111'],'3':['11110','00001','00001','01110','00001','00001','11110'],'4':['00010','00110','01010','10010','11111','00010','00010'],'5':['11111','10000','10000','11110','00001','00001','11110'],'6':['01110','10000','10000','11110','10001','10001','01110'],'7':['11111','00001','00010','00100','01000','01000','01000'],'8':['01110','10001','10001','01110','10001','10001','01110'],'9':['01110','10001','10001','01111','00001','00001','01110'],'.':['00000','00000','00000','00000','00000','00100','00100'],'/':['00001','00010','00010','00100','01000','01000','10000'],'·':['00000','00000','00000','00100','00100','00000','00000'],'⚑':['10000','11110','11010','11110','10000','10000','10000'],'▸':['00000','10000','11000','11100','11000','10000','00000']};
function pixelLabel(el){const label=el.textContent.trim();if(!label)return;const chars=[...label.toUpperCase().normalize('NFD').replace(/[\u0300-\u036f]/g,'')];if(!chars.length){el.textContent=label;return}const ns='http://www.w3.org/2000/svg',svg=document.createElementNS(ns,'svg');svg.setAttribute('viewBox',`0 0 ${chars.length*6-1} 7`);svg.setAttribute('width',`${(chars.length*6-1)/7}em`);svg.setAttribute('aria-hidden','true');svg.classList.add('pixel-label');chars.forEach((c,i)=>(glyphs[c]||[]).forEach((row,y)=>[...row].forEach((v,x)=>{if(v==='1'){let r=document.createElementNS(ns,'rect');r.setAttribute('x',i*6+x);r.setAttribute('y',y);r.setAttribute('width',1);r.setAttribute('height',1);svg.appendChild(r)}})));el.setAttribute('aria-label',label);el.replaceChildren(svg)}
document.querySelectorAll('.pixel').forEach(pixelLabel);
const buttons = document.querySelectorAll('[data-tab]');
function selectTab(tab) {
  buttons.forEach(button => {
    const active = button.dataset.tab === tab;
    button.setAttribute('aria-selected', String(active));
    document.getElementById(button.dataset.tab).hidden = !active;
  });
}
buttons.forEach(button => button.addEventListener('click', () => selectTab(button.dataset.tab)));
document.getElementById('theme').addEventListener('change', event => {
  const gentle = event.target.value === 'gentle';
  document.body.classList.toggle('gentle', gentle);
  document.getElementById('avatar').src = gentle ? 'assets/gentleman-cut.png' : 'assets/avatar-cut.png';
});
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
glyphs[':']=['00000','00100','00100','00000','00100','00100','00000'];
glyphs['-']=['00000','00000','00000','11111','00000','00000','00000'];
function pairing(value) {
  document.getElementById('pairing').hidden = !value.active;
  document.getElementById('workspace').hidden = value.active;
  if (value.active) {
    const fingerprint = document.getElementById('fingerprint');
    fingerprint.replaceChildren();
    fingerprint.setAttribute('aria-label', value.fingerprint);
    for (const part of value.fingerprint.match(/.{1,16}/g) || []) {
      const line = document.createElement('span'); line.textContent = part; pixelLabel(line); fingerprint.append(line);
    }
    document.getElementById('endpoint').textContent = value.endpoint;
  }
}
function connection(value) {
  document.getElementById('connection').textContent = value.state + (value.reason ? ' · ' + value.reason : '');
  if (value.state === 'Conectado') refresh();
}
let refreshVersion = 0;
async function refresh() {
  const version = ++refreshVersion;
  try {
    const result = await invoke('attention_list');
    if (version !== refreshVersion) return;
    document.getElementById('attention-error').textContent = '';
    const c = result.counts;
    document.getElementById('counts').textContent = `⚑ ${c.attention} pendientes · Te necesita: ${c.needs_you} · Falló: ${c.failed} · Terminó: ${c.finished} · Aviso: ${c.notice}`;
    const container = document.getElementById('items');
    container.replaceChildren();
    for (const item of result.items) {
      const card = document.createElement('article'); card.className = 'attention-card';
      const title = document.createElement('h3'); title.textContent = item.title; card.append(title);
      const meta = document.createElement('p'); meta.textContent = `${item.node} · ${item.session} · ${item.kind_label} · ${item.age}`; card.append(meta);
      if (item.detail) { const detail = document.createElement('p'); detail.textContent = item.detail; card.append(detail); }
      const note = document.createElement('input'); note.placeholder = 'Nota opcional'; note.setAttribute('aria-label', 'Nota opcional'); card.append(note);
      for (const [label, dismiss] of [['Resolver', false], ['Descartar', true]]) {
        const button = document.createElement('button'); button.textContent = label;
        button.addEventListener('click', async () => {
          button.disabled = true;
          try { await invoke('attention_resolve', { id: item.id, note: note.value || null, dismiss }); await refresh(); }
          catch (error) { document.getElementById('attention-error').textContent = String(error); }
          finally { button.disabled = false; }
        });
        card.append(button);
      }
      container.append(card);
    }
    if (!result.items.length) container.textContent = 'No hay pendientes.';
  } catch (error) { if (version === refreshVersion) document.getElementById('attention-error').textContent = String(error); }
}
async function init() {
  await listen('show-pending', () => selectTab('pending'));
  await listen('pairing', event => pairing(event.payload));
  await listen('conn-state', event => connection(event.payload));
  await listen('attention-changed', refresh);
  const snapshot = await invoke('bridge_snapshot');
  if (snapshot.pairing) pairing(snapshot.pairing);
  if (snapshot['conn-state']) connection(snapshot['conn-state']);
}
init().catch(error => { document.getElementById('connection').textContent = 'Sin conexión · ' + error; });
