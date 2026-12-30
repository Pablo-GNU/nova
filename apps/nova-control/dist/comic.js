(() => {
// Escape before introducing the small set of markup elements supported by Nova.
function renderMarkdown(text, attachments = []) {
  const escape = value => String(value).replace(/&/g, '&amp;').replace(/</g, '&lt;')
    .replace(/>/g, '&gt;').replace(/"/g, '&quot;').replace(/'/g, '&#39;');
  const escaped = escape(text);
  const names = new Set(attachments.map(file => escape((typeof file === 'string' ? file : file?.name) || '').split(/[/\\]/).pop()));
  const emoji = /[0-9#*]\uFE0F?\u20E3|\p{Extended_Pictographic}\uFE0F|\p{Emoji_Presentation}|[\uFE0E\uFE0F\u200D\u20E3]/gu;
  const stripEmoji = value => value.replace(/ *(?:(?:[0-9#*]\uFE0F?\u20E3|\p{Extended_Pictographic}\uFE0F|\p{Emoji_Presentation}|[\uFE0E\uFE0F\u200D\u20E3]) *)+/gu,
    match => match.startsWith(' ') && match.endsWith(' ') ? ' ' : match.replace(emoji, ''));
  const inline = line => {
    // Protect code spans and link destinations while cleaning visible text.
    let clean = '', end = 0;
    const protectedParts = /`[^`\n]+`|!?\[([^\]\n]*)\]\(([^)\n]*)\)/g;
    for (const match of line.matchAll(protectedParts)) {
      clean += stripEmoji(line.slice(end, match.index));
      clean += match[1] === undefined ? match[0] : `${match[0].startsWith('!') ? '!' : ''}[${stripEmoji(match[1])}](${match[2]})`;
      end = match.index + match[0].length;
    }
    clean += stripEmoji(line.slice(end));
    const startsWithEmoji = /^ *(?:[0-9#*]\uFE0F?\u20E3|\p{Extended_Pictographic}\uFE0F|\p{Emoji_Presentation})/u.test(line);
    return (startsWithEmoji ? clean.trimStart() : clean).replace(/`([^`\n]+)`|!?\[([^\]\n]*)\]\(([^)\n]*)\)|\*\*([^*\n]+)\*\*|\*([^*\n]+)\*/g,
    (_, code, label, target, bold, italic) => {
      if (code !== undefined) return `<code>${code}</code>`;
      if (label !== undefined) {
        const name = target.split(/[/\\]/).pop();
        if (!/^(?:[a-z][a-z\d+.-]*:|\/\/)/i.test(target) && name && names.has(name)) return `<a class="file-link" data-file="${name}" role="link" tabindex="0">${label}</a>`;
        return /^https?:\/\//i.test(target) ? `${label} (${stripEmoji(target)})` : label;
      }
      return bold !== undefined ? `<strong>${bold.trimStart()}</strong>` : `<em>${italic.trimStart()}</em>`;
    });
  };
  let result = '', list = null, previousText = false;
  const lines = escaped.split('\n');
  // Split on pipes outside code spans; escaping has already happened above.
  const cells = line => {
    line = line.trim().replace(/^\|/, '').replace(/\|$/, '');
    const out = []; let cell = '', code = false;
    for (const ch of line) {
      if (ch === '`') code = !code;
      if (ch === '|' && !code) { out.push(cell); cell = ''; } else cell += ch;
    }
    out.push(cell); return out;
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i], header = cells(line), separator = i + 1 < lines.length ? cells(lines[i+1]) : [];
    if (line.includes('|') && header.length === separator.length && separator.every(c => /^\s*:?-{3,}:?\s*$/.test(c))) {
      if (list) { result += `</${list}>`; list = null; }
      if (previousText) result += '<br>';
      const align = separator.map(c => { c = c.trim(); return c.startsWith(':') && c.endsWith(':') ? 'center' : c.startsWith(':') ? 'left' : c.endsWith(':') ? 'right' : ''; });
      const attr = n => align[n] ? ` style="text-align:${align[n]}"` : '';
      result += '<table><thead><tr>' + header.map((c,n) => `<th${attr(n)}>${inline(c)}</th>`).join('') + '</tr></thead><tbody>';
      i++;
      while (i + 1 < lines.length && lines[i+1].includes('|') && lines[i+1].trim()) {
        const row = cells(lines[++i]);
        result += '<tr>' + header.map((_, n) => `<td${attr(n)}>${inline(row[n] || '')}</td>`).join('') + '</tr>';
      }
      result += '</tbody></table>'; previousText = false; continue;
    }
    const heading = line.match(/^ {0,3}(#{1,6})[ \t]+(.+?)\s*$/);
    if (heading) {
      if (list) { result += `</${list}>`; list = null; }
      const level = heading[1].length;
      result += `<h${level}>${inline(heading[2])}</h${level}>`;
      previousText = false; continue;
    }
    const match = line.match(/^\s*(?:(-)|\d+\.)\s+(.+)$/);
    const kind = match ? (match[1] ? 'ul' : 'ol') : null;
    if (list && list !== kind) { result += `</${list}>`; list = null; }
    if (kind) {
      if (!list) { result += `<${kind}>`; list = kind; }
      result += `<li>${inline(match[2])}</li>`;
      previousText = false;
    } else {
      if (previousText) result += '<br>';
      result += inline(line);
      previousText = true;
    }
  }
  if (list) result += `</${list}>`;
  return result;
}
// Geometry and self-measuring layout ported from the approved 04 artboard.
const FACE_BOXES={pablo:{x:.10,y:0,width:.80,height:.73},gentle:{x:0,y:.17,width:1,height:.68}};
const FACE_MARGIN=8;
// A single slot and Pablo-based placement govern both avatars.
function slotFor(frame) {
  const size = Math.min(frame.width <= 600 ? 300 : 320, Math.max(1, frame.width - 24));
  const x = frame.width <= 600 ? 0 : 26;
  const bottom = frame.width <= 600 ? 42 : 40;
  return {x, y: frame.height - bottom - size, width: size, height: size};
}
function balloonRect(slot, frame) {
  const face = faceBox(slot, false), point = mouthPoint(slot, false);
  const height = frame.balloonHeight;
  const space = frame.width - (face.x + face.width) - 14;
  if (space >= 178) {
    const gap = Math.min(32, space - 170);
    const x = face.x + face.width + gap;
    return {x, y: Math.max(8, Math.min(frame.height - height - 8, point.y - height / 2)), width: frame.width - 14 - x, height, mode: 'side'};
  }
  const width = Math.max(1, frame.width - 24);
  return {x: 12, y: Math.max(8, face.y - 8 - height), width, height, mode: 'above'};
}
function faceBox(box,gentle){const f=FACE_BOXES[gentle?'gentle':'pablo'];return {x:box.x+box.width*f.x,y:box.y+box.height*f.y,width:box.width*f.width,height:box.height*f.height}}
function separated(a,b,margin=FACE_MARGIN){return a.x+a.width+margin<=b.x||b.x+b.width+margin<=a.x||a.y+a.height+margin<=b.y||b.y+b.height+margin<=a.y}
function avoidFace(box,face,frameWidth,kind){if(separated(box,face))return box;const right=face.x+face.width+FACE_MARGIN,available=frameWidth-right-14;if(kind==='composer'&&available>=120)return {...box,x:right,width:Math.min(box.width,available)};const top=face.y-FACE_MARGIN-box.height;if(top>=8)return {...box,y:top};return {...box,x:right,width:Math.max(1,Math.min(box.width,available))}}
function boxesOverlap(a,b){return a.left<b.right&&a.right>b.left&&a.top<b.bottom&&a.bottom>b.top}
function historyViewportHeight(historyTop,balloonTop){return Math.max(0,Math.min(270,balloonTop-historyTop-13))}
function wholeLines(scrollHeight,lineHeight,min,max){return Math.max(min,Math.min(max,Math.ceil((scrollHeight-1)/lineHeight)))}
function historyPriority(faceTop,requiredHeight){return Math.max(0,Math.min(180,faceTop-8-requiredHeight-22))}
function sideHistoryPriority(frameHeight,requiredHeight,inputTop){return Math.max(0,Math.min(180,frameHeight-Math.ceil(requiredHeight/.65),inputTop-12-requiredHeight-22))}
function gentlemanSidePoint(box){return {x:box.x+box.width*.994,y:box.y+box.height*((56.5+130)/320)}}
const GENTLE_EYES={leftRight:149,rightLeft:174,centerY:69,imageWidth:320,imageHeight:207};
function mouthPoint(box,gentle){const e=GENTLE_EYES;return {x:box.x+box.width*(gentle?(e.leftRight+e.rightLeft)/(2*e.imageWidth):.814),y:box.y+box.height*(gentle?((e.imageWidth-e.imageHeight)/2+e.centerY)/e.imageWidth:.52)}}
function placeNova(box,face,point,frameWidth,frameHeight,forceAbove=false){const space=frameWidth-(face.x+face.width)-14;if(!forceAbove&&space>=178){const gap=Math.min(32,space-170),width=Math.min(box.width,space-gap);return {x:face.x+face.width+gap,y:Math.max(8,Math.min(frameHeight-box.height-8,point.y-box.height/2)),width,height:box.height,mode:'side'}}const width=Math.min(box.width,frameWidth-24);return {x:Math.max(12,Math.min(point.x-35,frameWidth-width-12)),y:Math.max(8,face.y-8-box.height),width,height:box.height,mode:'above'}}
function tailGeometry(w,h,type,tip,halfWidth=12){if(type==='nova-above'){const x=Math.max(halfWidth+12,Math.min(w-halfWidth-12,tip.x));return {x1:x-halfWidth,y1:h-3,x2:x+halfWidth,y2:h-3,tip}}const center=Math.max(24,Math.min(h-27,tip.y-35));return {x1:3,y1:center+12,x2:3,y2:center-12,tip}}
function balloonPath(w,h,type,tip,halfWidth=12){const r=8,b=h-3,right=w-3,t=tailGeometry(w,h,type,tip,halfWidth);let d=`M ${r} 3 H ${right-r} V 5 H ${right} V ${b-r} H ${right-3} V ${b} `;if(type==='user')d+=`H ${right-25} L ${right-8} ${b+20} L ${right-55} ${b} `;if(type==='nova-above')d+=`H ${t.x2} L ${tip.x} ${tip.y} L ${t.x1} ${b} `;d+=`H ${r} V ${b-3} H 3 `;if(type==='nova')d+=`V ${t.y1} L ${tip.x} ${tip.y} L 3 ${t.y2} `;d+=`V ${r} H ${r} Z`;return d}
const eyeCache=new WeakMap();
function eyeOverlap(frame){if(!frame.classList.contains('gentle')||!frame.querySelector('.nova-line'))return 0;const tri=frame._eyeTriangle,img=frame.querySelector('.art img');if(!tri||!img||!img.complete||!img.naturalWidth)return 1;try{let pixels=eyeCache.get(img);if(!pixels){const canvas=document.createElement('canvas');canvas.width=img.naturalWidth;canvas.height=img.naturalHeight;const context=canvas.getContext('2d',{willReadFrequently:true});context.drawImage(img,0,0);pixels=context.getImageData(0,0,canvas.width,canvas.height);eyeCache.set(img,pixels)}const {a,b,c,sprite}=tri,scale=Math.min(sprite.width/pixels.width,sprite.height/pixels.height),left=sprite.x+(sprite.width-pixels.width*scale)/2,top=sprite.y+(sprite.height-pixels.height*scale)/2,cross=(p,u,v)=>(p.x-v.x)*(u.y-v.y)-(u.x-v.x)*(p.y-v.y),distance=(p,u,v)=>{const dx=v.x-u.x,dy=v.y-u.y,t=Math.max(0,Math.min(1,((p.x-u.x)*dx+(p.y-u.y)*dy)/(dx*dx+dy*dy)));return Math.hypot(p.x-u.x-t*dx,p.y-u.y-t*dy)};for(let y=0;y<=GENTLE_EYES.centerY+4;y++)for(let x=0;x<pixels.width;x++){if(pixels.data[(y*pixels.width+x)*4+3]<17)continue;const p={x:left+(x+.5)*scale,y:top+(y+.5)*scale},d=[cross(p,a,b),cross(p,b,c),cross(p,c,a)],inside=!(d.some(v=>v<0)&&d.some(v=>v>0));if(inside||Math.min(distance(p,a,b),distance(p,b,c),distance(p,c,a))<=2.5)return 1}return 0}catch(e){return 1}}
function visibleRect(el,clip){const r=el.getBoundingClientRect();if(!clip)return r;const c=clip.getBoundingClientRect(),v={left:Math.max(r.left,c.left),right:Math.min(r.right,c.right),top:Math.max(r.top,c.top),bottom:Math.min(r.bottom,c.bottom)};return v.right>v.left&&v.bottom>v.top?v:null}
function scrollbarState(owner,content){if(!owner||!content)return {bad:0,double:0,dead:0};const style=getComputedStyle(content),needed=content.scrollHeight>content.clientHeight+1,native=needed&&['auto','scroll'].includes(style.overflowY)&&style.scrollbarWidth!=='none'&&getComputedStyle(content,'::-webkit-scrollbar').display!=='none',bars=[...owner.querySelectorAll(':scope > .pixel-scrollbar')].filter(el=>!el.hidden&&el.getBoundingClientRect().width>0&&el.getBoundingClientRect().height>0);let dead=0;for(const bar of bars){const thumb=bar.querySelector('.thumb');if(!thumb){dead++;continue}const track=bar.getBoundingClientRect(),t=thumb.getBoundingClientRect(),travel=track.height-t.height,expected=content.scrollTop/Math.max(1,content.scrollHeight-content.clientHeight),actual=travel>0?(t.top-track.top)/travel:0;if(Math.abs(expected-actual)>.1)dead++}return {bad:needed&&!native&&!bars.length?1:0,double:(native?1:0)+bars.length>1?1:0,dead}}
function resizeHistory(frame){const history=frame.querySelector('.history-scroll'),balloon=frame.querySelector('.nova-line'),composer=frame.querySelector('.composer'),hr=history&&history.getBoundingClientRect(),nr=balloon&&balloon.getBoundingClientRect();frame.dataset.historyBottom=hr?String(hr.bottom):'';frame.dataset.currentTop=nr?String(nr.top):'';const nodes=[...frame.querySelectorAll('.history-scroll .old,.history-scroll .user-line,.history-scroll .history-item,.stage .nova-line,.stage .composer')],rects=nodes.map(el=>visibleRect(el,el.closest('.history-scroll'))).filter(Boolean);if(frame._faceRect)rects.push(frame._faceRect);let count=0;for(let i=0;i<rects.length;i++)for(let j=i+1;j<rects.length;j++)if(boxesOverlap(rects[i],rects[j]))count++;const sticker=frame.querySelector('.nova-line .burst');if(sticker){const sr=sticker.getBoundingClientRect();for(const el of frame.querySelectorAll('.history-scroll span,.nova-line > span,.composer .input')){const tr=visibleRect(el,el.closest('.history-scroll'));if(tr&&boxesOverlap(sr,tr))count++}if(frame._faceRect&&boxesOverlap(sr,frame._faceRect))count++;for(const el of frame.querySelectorAll('.history-scroll .old,.history-scroll .user-line,.history-scroll .history-item,.composer')){const r=visibleRect(el,el.closest('.history-scroll'));if(r&&boxesOverlap(sr,r))count++}}frame.dataset.overlap=String(count);const states=[scrollbarState(balloon,balloon&&balloon.querySelector(':scope > span')),scrollbarState(composer,composer&&composer.querySelector('.input')),scrollbarState(history,history)];frame.dataset.textOverflowUnscrollable=String(states.reduce((n,x)=>n+x.bad,0));frame.dataset.doubleScrollbars=String(states.reduce((n,x)=>n+x.double,0));frame.dataset.deadScrollbars=String(states.reduce((n,x)=>n+x.dead,0));let halfLine=false;for(const el of frame.querySelectorAll('.nova-line > span,.composer .input')){const st=getComputedStyle(el),line=parseFloat(st.lineHeight),padding=parseFloat(st.paddingTop)+parseFloat(st.paddingBottom),content=el.clientHeight-padding;if(line>0&&Math.abs(content-Math.round(content/line)*line)>1)halfLine=true}frame.dataset.halfLine=halfLine?'1':'0';const current=balloon&&balloon.querySelector(':scope > span');if(current){const st=getComputedStyle(current),line=parseFloat(st.lineHeight),padding=parseFloat(st.paddingTop)+parseFloat(st.paddingBottom);frame.dataset.currentLines=line>0?String(Math.max(0,Math.floor((current.clientHeight-padding+1)/line))):'0'}else frame.dataset.currentLines='0';frame.dataset.tailEyeOverlap=String(eyeOverlap(frame));let clipped=false;if(history&&hr)history.querySelectorAll('.history-item span').forEach(span=>{for(const r of span.getClientRects())if((r.top<hr.top&&r.bottom>hr.top+32)||(r.top<hr.bottom-32&&r.bottom>hr.bottom))clipped=true});frame.dataset.clippedText=clipped?'1':'0';const all=[...document.querySelectorAll('.frame')];document.body.dataset.overlaps=String(all.reduce((n,f)=>n+Number(f.dataset.overlap||0),0));document.body.dataset.tailEyeOverlaps=String(all.reduce((n,f)=>n+Number(f.dataset.tailEyeOverlap||0),0));document.body.dataset.clippedTexts=String(all.reduce((n,f)=>n+Number(f.dataset.clippedText||0),0));document.body.dataset.textOverflowUnscrollable=String(all.reduce((n,f)=>n+Number(f.dataset.textOverflowUnscrollable||0),0));document.body.dataset.halfLines=String(all.reduce((n,f)=>n+Number(f.dataset.halfLine||0),0));document.body.dataset.doubleScrollbars=String(all.reduce((n,f)=>n+Number(f.dataset.doubleScrollbars||0),0));document.body.dataset.deadScrollbars=String(all.reduce((n,f)=>n+Number(f.dataset.deadScrollbars||0),0));document.body.dataset.abovePlacements=String(all.filter(f=>f.classList.contains('gentle')&&f.dataset.novaPlacement==='above').length)}
const art=(g)=>g?'<img class="layer" draggable="false" src="assets/gentleman-eyes.png" alt=""><img class="layer moustache" draggable="false" src="assets/gentleman-moustache.png" alt="">':'<img class="layer" draggable="false" src="assets/avatar-base.png" alt=""><img class="layer interior" draggable="false" src="assets/avatar-mouth-open.png" alt=""><img class="layer jaw" draggable="false" src="assets/avatar-jaw.png" alt="">';
function prepareLines(frame){const history=frame.querySelector('.history-scroll'),balloon=frame.querySelector('.nova-line'),text=balloon&&balloon.querySelector(':scope > span'),input=frame.querySelector('.composer .input'),gentle=frame.classList.contains('gentle');if(input){input.style.height='auto';const style=getComputedStyle(input),line=parseFloat(style.lineHeight),padding=parseFloat(style.paddingTop)+parseFloat(style.paddingBottom);if(line>0)input.style.height=(wholeLines(input.scrollHeight-padding,line,3,4)*line+padding)+'px'}if(!balloon||!text||!history)return;const scrollTop=text.scrollTop;text._layoutScrollTop=scrollTop;text.style.height='auto';const style=getComputedStyle(text),line=parseFloat(style.lineHeight),padding=parseFloat(style.paddingTop)+parseFloat(style.paddingBottom);if(line>0&&!text.querySelector('.message-attachments')){const limit=frame.classList.contains('narrow')?7:9,lines=wholeLines(text.scrollHeight-padding,line,1,limit);text.style.height=(lines*line+padding)+'px';}text.scrollTop=scrollTop;}
function fitCurrentBalloon(balloon, available) {
  const content = balloon.querySelector(':scope > span');
  if (!content) return;
  const existingCap = parseFloat(balloon.style.maxHeight);
  const hasAttachments = Boolean(content.querySelector('.message-attachments'));
  if (!hasAttachments && Number.isFinite(existingCap)) available = Math.min(available, existingCap);
  available = Math.max(hasAttachments ? 0 : 40, available);
  balloon.style.maxHeight = 'none';
  const height = balloon.getBoundingClientRect().height, overhead = height - content.clientHeight;
  balloon.style.maxHeight = available + 'px';
  const style = getComputedStyle(content), line = parseFloat(style.lineHeight), padding = parseFloat(style.paddingTop) + parseFloat(style.paddingBottom);
  const space = Math.max(0, available - overhead - padding);
  if (height > available && hasAttachments) content.style.height = Math.max(0, available - overhead) + 'px';
  else if (height > available && line > 0) content.style.height = (Math.max(1, Math.floor(space / line)) * line + padding) + 'px';
  if (content._layoutScrollTop != null) { content.scrollTop = content._layoutScrollTop; delete content._layoutScrollTop; }
}
function draw(frame){const layoutStage=frame.querySelector('.stage'),slot=slotFor({width:layoutStage.clientWidth,height:layoutStage.clientHeight}),character=frame.querySelector('.art');Object.assign(character.style,{left:slot.x+'px',top:slot.y+'px',bottom:'auto',width:slot.width+'px',height:slot.height+'px'});const initialBalloon=layoutStage.querySelector('.nova-line');if(initialBalloon){const initialRect=balloonRect(slot,{width:layoutStage.clientWidth,height:layoutStage.clientHeight,balloonHeight:0});initialBalloon.style.width=initialRect.width+'px';initialBalloon.style.right='auto'}prepareLines(frame);const adjustedSlot=slotFor({width:layoutStage.clientWidth,height:layoutStage.clientHeight});Object.assign(character.style,{left:adjustedSlot.x+'px',top:adjustedSlot.y+'px',width:adjustedSlot.width+'px',height:adjustedSlot.height+'px'});const thought=frame.querySelector('.thought');if(thought){thought.style.left=(adjustedSlot.x+adjustedSlot.width*.5-10)+'px';thought.style.top=(adjustedSlot.y-114)+'px';thought.style.bottom='auto';const trail=thought.querySelector('circle:last-of-type');if(trail)trail.setAttribute('cy',frame.classList.contains('gentle')?114+adjustedSlot.height*.1:114)}const stage=frame.querySelector('.stage'),frameRect=stage.getBoundingClientRect(),originX=frameRect.left+stage.clientLeft,originY=frameRect.top+stage.clientTop,image=frame.querySelector('.art').getBoundingClientRect(),gentle=frame.classList.contains('gentle');const sprite={x:image.left-originX,y:image.top-originY,width:image.width,height:image.height},face=faceBox(sprite,false),balloon=stage.querySelector('.nova-line'),candidate=balloon&&balloonRect(sprite,{width:stage.clientWidth,height:stage.clientHeight,balloonHeight:balloon.getBoundingClientRect().height}),fitScale=candidate&&candidate.mode==='above'?Math.min(.8,Math.max(.05,2*(sprite.y+sprite.height*.5-candidate.y-candidate.height-FACE_MARGIN)/sprite.height)):.8,inset=(1-fitScale)/2,gentleSprite={x:sprite.x+sprite.width*inset,y:sprite.y+sprite.height*inset,width:sprite.width*fitScale,height:sprite.height*fitScale},point=gentle?gentlemanSidePoint(gentleSprite):mouthPoint(sprite,false);character.style.setProperty('--gentle-size',(fitScale*100)+'%');frame._faceRect={left:originX+face.x,right:originX+face.x+face.width,top:originY+face.y,bottom:originY+face.y+face.height};const nova=stage.querySelector('.nova-line');if(nova)nova.style.maxHeight=Math.max(80,stage.clientHeight*.65)+'px';const elements=[...frame.querySelectorAll('[data-tail]')].sort((a,b)=>Number(b.classList.contains('composer'))-Number(a.classList.contains('composer')));elements.forEach(el=>{if(el===nova&&!el.closest('.history-scroll')){const cr=frame.querySelector('.composer').getBoundingClientRect();fitCurrentBalloon(el,Math.max(0,cr.top-originY-20));}if(el.closest('.history-scroll')){const r=el.getBoundingClientRect();el.querySelector('path').setAttribute('d',balloonPath(r.width,r.height,'none',{x:0,y:0}));return}let b=el.getBoundingClientRect(),box={x:b.left-originX,y:b.top-originY,width:b.width,height:b.height},type=el.dataset.tail,placed=box;if(type==='nova'){placed=balloonRect(sprite,{width:stage.clientWidth,height:stage.clientHeight,balloonHeight:box.height});frame.dataset.novaPlacement=placed.mode;type=placed.mode==='above'?'nova-above':'nova'}else if(el.classList.contains('composer')){if(!separated(box,face)){const y=face.y+face.height+FACE_MARGIN;placed=y+box.height<=stage.clientHeight-4?{...box,y}:avoidFace(box,face,stage.clientWidth,'balloon')}}else placed=avoidFace(box,face,frame.clientWidth,'balloon');if(!el.classList.contains('composer')){const cr=frame.querySelector('.composer').getBoundingClientRect(),obstacle={left:cr.left-originX-12,right:cr.right-originX+12,top:cr.top-originY-12,bottom:cr.bottom-originY+32},candidate={left:placed.x,right:placed.x+placed.width,top:placed.y,bottom:placed.y+placed.height};if((el===nova&&candidate.bottom>obstacle.top)||boxesOverlap(candidate,obstacle))placed={...placed,y:Math.max(8,obstacle.top-placed.height)}}if(placed.x!==box.x||placed.y!==box.y||placed.width!==box.width){el.style.left=placed.x+'px';el.style.top=placed.y+'px';el.style.right='auto';el.style.bottom='auto';el.style.width=placed.width+'px';b=el.getBoundingClientRect();box={x:b.left-originX,y:b.top-originY,width:b.width,height:b.height}}const target=point;const tip={x:target.x-box.x,y:target.y-box.y};el.querySelector('path').setAttribute('d',balloonPath(box.width,box.height,type,tip));if(el.dataset.tail==='nova'){const overlay=frame.querySelector('.gentle-tail');if(overlay){const show=gentle&&type==='nova-above';overlay.hidden=!show;if(gentle){const t=tailGeometry(box.width,box.height,type,tip);frame._eyeTriangle={a:{x:box.x+t.x1,y:box.y+t.y1},b:{x:box.x+tip.x,y:box.y+tip.y},c:{x:box.x+t.x2,y:box.y+t.y2},sprite:gentleSprite};if(show)overlay.querySelector('path').setAttribute('d',`M ${box.x+t.x1} ${box.y+t.y1} L ${box.x+tip.x} ${box.y+tip.y} L ${box.x+t.x2} ${box.y+t.y2} Z`)}}}});resizeHistory(frame)}

function drawMobile(frame) {
  const stage = frame.querySelector('.stage'), art = frame.querySelector('.art');
  const balloon = stage.querySelector('.nova-line'), composer = stage.querySelector('.composer');
  const overlay = frame.querySelector('.gentle-tail');
  if (overlay) overlay.hidden = true;
  ['left', 'top', 'bottom', 'width', 'height'].forEach(key => art.style.removeProperty(key));
  if (balloon) {
    balloon.style.removeProperty('max-height');
    balloon.querySelector(':scope > span').style.removeProperty('height');
    const b = balloon.getBoundingClientRect(), a = art.getBoundingClientRect();
    const tip = {x: a.right - b.left - 8, y: a.top + a.height * .5 - b.top};
    balloon.querySelector('path').setAttribute('d', balloonPath(b.width, b.height, 'nova', tip));
  }
  const c = composer.getBoundingClientRect();
  composer.querySelector('path').setAttribute('d', balloonPath(c.width, c.height, 'none', {x:0,y:0}));
}

// Split free space at obstacle edges rather than enumerating every rectangle.
function thoughtCandidates(area, obstacles, art) {
  let free = [area];
  for (const obstacle of obstacles) {
    const next = [];
    for (const r of free) {
      if (r.right <= obstacle.left || r.left >= obstacle.right ||
          r.bottom <= obstacle.top || r.top >= obstacle.bottom) {
        next.push(r);
        continue;
      }
      if (obstacle.left > r.left) next.push({...r, right:obstacle.left});
      if (obstacle.right < r.right) next.push({...r, left:obstacle.right});
      if (obstacle.top > r.top) next.push({...r, bottom:obstacle.top});
      if (obstacle.bottom < r.bottom) next.push({...r, top:obstacle.bottom});
    }
    free = next.filter((r, i) => !next.some((s, j) => i !== j &&
      s.left <= r.left && s.top <= r.top && s.right >= r.right && s.bottom >= r.bottom &&
      (s.left < r.left || s.top < r.top || s.right > r.right || s.bottom > r.bottom || j < i)));
  }
  return free.map(r => {
    const width = Math.min(160, r.right - r.left, (r.bottom - r.top) * 4 / 3);
    const height = width * .75;
    const above = r.bottom <= art.top;
    const x = Math.max(r.left, Math.min(r.right - width,
      above ? art.right - width / 2 : art.right));
    const y = Math.max(r.top, Math.min(r.bottom - height, above ? art.top - height : art.top));
    const gapX = Math.max(0, art.left - x - width, x - art.right);
    const gapY = Math.max(0, art.top - y - height, y - art.bottom);
    const side = above ? 0 : x >= art.right ? 1 : 2;
    return {rect:{left:x, top:y, right:x + width, bottom:y + height},
      width, gap:Math.hypot(gapX, gapY), side};
  });
}
function chooseThought(candidates) {
  return candidates.sort((a, b) => {
    const aNear = a.gap <= 40, bNear = b.gap <= 40;
    if (aNear !== bNear) return aNear ? -1 : 1;
    if (a.side !== b.side) return a.side - b.side;
    return b.width - a.width || a.gap - b.gap;
  })[0];
}
function thoughtRect(area, obstacles, art) {
  const clear = thoughtCandidates(area, [...obstacles, art], art).filter(c => c.width >= 80);
  const choice = chooseThought(clear.length ? clear : thoughtCandidates(area, obstacles, art));
  return choice ? choice.rect : {left:area.left, top:area.top, right:area.left, bottom:area.top};
}
// Reserve the whole animated rotation envelope, not just the current animation frame.
function thoughtArtBounds(art, bounds) {
  const x = bounds.left + art.offsetLeft, y = bounds.top + art.offsetTop;
  const w = art.offsetWidth, h = art.offsetHeight, ox = w / 2, oy = h * .6;
  const points = [];
  for (const angle of [0, -7, -12]) {
    const rad = angle * Math.PI / 180, cos = Math.cos(rad), sin = Math.sin(rad);
    for (const px of [0, w]) for (const py of [0, h]) {
      points.push({x:x + ox + (px - ox) * cos - (py - oy) * sin,
        y:y + oy + (px - ox) * sin + (py - oy) * cos});
    }
  }
  return {left:Math.min(...points.map(p => p.x)) - 2,
    top:Math.min(...points.map(p => p.y)) - 2,
    right:Math.max(...points.map(p => p.x)) + 2,
    bottom:Math.max(...points.map(p => p.y)) + 2};
}
function positionThought(frame) {
  const thought = frame.querySelector('.thought');
  if (!thought || thought.hidden) return;
  const stage = frame.querySelector('.stage'), bounds = stage.getBoundingClientRect();
  const area = {left:bounds.left + 3, top:bounds.top + 3,
    right:Math.max(bounds.left + 3, bounds.right - 3),
    bottom:Math.max(bounds.top + 3, bounds.bottom - 3)};
  const obstacles = ['.history-scroll', '.composer', '#chat-stop', '.led', '.nova-line']
    .map(selector => frame.querySelector(selector)).filter(el => el && !el.hidden && el.isConnected)
    .map(el => el.getBoundingClientRect());
  const art = frame.querySelector('.art');
  let artBounds = thoughtArtBounds(art, bounds);
  const clear = thoughtCandidates(area, [...obstacles, artBounds], artBounds);
  if (!document.documentElement.classList.contains('platform-mobile') && stage.clientWidth < 400 &&
      !clear.some(candidate => candidate.width >= 80)) {
    const size = Math.min(art.offsetWidth, Math.max(0, (stage.clientWidth - 110) / 1.23));
    const bottom = art.offsetTop + art.offsetHeight;
    Object.assign(art.style, {width:size + 'px', height:size + 'px', top:(bottom - size) + 'px'});
    artBounds = thoughtArtBounds(art, bounds);
  }
  const result = thoughtRect(area, obstacles, artBounds);
  Object.assign(thought.style, {left:(result.left - bounds.left) + 'px',
    top:(result.top - bounds.top) + 'px', bottom:'auto',
    width:(result.right - result.left) + 'px', height:(result.bottom - result.top) + 'px'});
  const trail = thought.querySelector('circle:last-of-type');
  if (trail) trail.setAttribute('cy', 114);
}

let frame, history, stage, current, character, observer, generation = 0;
let following = true, currentStreaming = false;
function shouldFollow(scrollTop, scrollHeight, clientHeight, userScrolledUp) {
  return !userScrolledUp || scrollHeight - clientHeight - scrollTop <= 4;
}
function requireFrame() {
  if (!frame) throw new Error('Comic.init(rootEl) must be called first');
}
function relayout() {
  requireFrame();
  if (!frame.getBoundingClientRect().width || !frame.getBoundingClientRect().height) return;
  frame.classList.toggle('narrow', frame.clientWidth <= 600);
  frame.querySelectorAll('[data-tail]').forEach(el => {
    ['left', 'right', 'top', 'bottom', 'width'].forEach(key => el.style.removeProperty(key));
  });
  if (document.documentElement?.classList.contains('platform-mobile')) {
    drawMobile(frame);
  } else {
    draw(frame);
  }
  positionThought(frame);
  history.querySelectorAll('.history-item').forEach(el => {
    const box = el.getBoundingClientRect();
    el.querySelector('path').setAttribute('d', balloonPath(box.width, box.height, 'none', {x: 0, y: 0}));
  });
}
function init(rootEl) {
  if (!rootEl) throw new Error('Comic.init requires a frame');
  if (observer) observer.disconnect();
  frame = rootEl;
  history = frame.querySelector('.history-scroll');
  stage = frame.querySelector('.stage');
  current = frame.querySelector('.nova-line');
  character = frame.querySelector('.art');
  if (!history || !stage || !current || !character || !frame.querySelector('.composer .input')) {
    throw new Error('Comic frame is incomplete');
  }
  current.remove();
  following = true;
  currentStreaming = false;
  current.querySelector(':scope > span').addEventListener('scroll', event => {
    if (!currentStreaming) return;
    const span = event.currentTarget;
    following = shouldFollow(span.scrollTop, span.scrollHeight, span.clientHeight, true);
  });
  history.addEventListener('scroll', () => resizeHistory(frame));
  history.addEventListener('wheel', event => {
    if (event.ctrlKey) return;
    const before = history.scrollTop;
    history.scrollTop += event.deltaY;
    if (history.scrollTop !== before) event.preventDefault();
  }, {passive: false});
  history.addEventListener('keydown', event => {
    const amount = event.key === 'ArrowDown' ? 40 : event.key === 'ArrowUp' ? -40 :
      event.key === 'PageDown' ? history.clientHeight : event.key === 'PageUp' ? -history.clientHeight : 0;
    if (amount) { history.scrollTop += amount; event.preventDefault(); }
  });
  observer = new ResizeObserver(() => relayout());
  observer.observe(frame);
  frame.querySelector('.composer .input').addEventListener('input', event => {
    const input = event.currentTarget;
    relayout();
    if (input.selectionStart === input.value.length && input.selectionEnd === input.value.length) {
      input.scrollTop = input.scrollHeight;
    }
  });
  if (document.fonts) document.fonts.ready.then(() => {
    relayout();
    history.scrollTop = history.scrollHeight;
    requestAnimationFrame(relayout);
  });
  relayout();
}
const actionable = new Map();
const questionCards = new Map();
let focusedAsk = null;
function pendingAsks() {
  const unique = new Set();
  for (const {asks} of actionable.values()) {
    for (const ask of asks) if (!ask.resolved) unique.add(ask);
  }
  return [...unique];
}
function showPending(step = 0) {
  const pending = pendingAsks();
  if (!pending.length) return false;
  const index = Math.max(0, pending.indexOf(focusedAsk));
  focusedAsk = pending[(index + step + pending.length) % pending.length];
  refreshAsks();
  relayout();
  const target = [...actionable].find(([, entry]) => entry.asks.includes(focusedAsk));
  if (target) {
    target[0].scrollIntoView({block: 'center', behavior: 'instant'});
    target[0].querySelector('.ask-group')?.scrollIntoView({block: 'nearest'});
  }
  return true;
}
function navigateQuestions(text) {
  const intent = text.trim().toLowerCase().normalize('NFD').replace(/[\u0300-\u036f]/g, '').replace(/[.!?]+$/, '');
  if (/^(muestrame una( pregunta)?|ver preguntas pendientes)$/.test(intent)) return showPending();
  if (!focusedAsk || pendingAsks().length < 2) return false;
  if (/^(pasa (a )?la siguiente|siguiente( pregunta)?)$/.test(intent)) return showPending(1);
  if (/^(vuelve a la anterior|anterior( pregunta)?)$/.test(intent)) return showPending(-1);
  return false;
}
let chip;
function attachAsks(owner, asks, onAnswer) {
  const hadAsks = actionable.delete(owner);
  if (asks && asks.length) actionable.set(owner, {asks, onAnswer});
  if (hadAsks || (asks && asks.length)) refreshAsks();
}
function refreshAsks() {
  if (focusedAsk && !pendingAsks().includes(focusedAsk)) focusedAsk = null;
  if (!frame) return;
  if (!chip) {
    chip = document.createElement('button');
    chip.type = 'button'; chip.className = 'ask-chip';
    chip.addEventListener('click', () => {
      if (focusedAsk) { showPending(1); return; }
      const target = [...actionable].find(([, entry]) => entry.asks.some(ask => !ask.resolved));
      if (target) target[0].scrollIntoView({block: 'center', behavior: 'smooth'});
    });
    frame.append(chip);
  }
  let count = 0;
  for (const [owner, entry] of actionable) {
    const old = owner.querySelector('.ask-list');
    const active = document.activeElement;
    const restoreFocus = old && active && old.contains(active) ? active : null;
    if (old) old.remove();
    const list = document.createElement('div'); list.className = 'ask-list';
    for (const ask of entry.asks) {
      if (ask.resolved) { questionCards.delete(`${ask.attention_id}:${ask.question_id}`); continue; }
      count++;
      if (focusedAsk && ask !== focusedAsk) continue;
      const group = document.createElement('div'); group.className = 'ask-group';
      if (!ask.answered && Array.isArray(ask.question?.following) && ask.question.following.length) {
        const count = 1 + ask.question.following.length;
        const title = document.createElement('div'); title.textContent = `${count} preguntas de ${ask.node}`; group.append(title);
        const button = document.createElement('button'); button.type = 'button'; button.className = 'choice'; button.textContent = `Responder las ${count} preguntas`;
        button.addEventListener('click', () => window.openAttentionItem?.(ask.attention_id)); group.append(button); list.append(group); continue;
      }
      if (ask.question && !ask.answered && window.QuestionCard && typeof window.QuestionCard.create === 'function') {
        const key = `${ask.attention_id}:${ask.question_id}`;
        let saved = questionCards.get(key);
        if (!saved || saved.ask !== ask) {
          saved = {card: window.QuestionCard.create(document, {frame:false, onSubmit: answer => entry.onAnswer(ask, answer)}), ask, busy: undefined, error: undefined};
          questionCards.set(key, saved);
          saved.card.update({key, title:ask.title, options:ask.options, question:ask.question});
        }
        if (saved.error !== ask.error || saved.busy !== !!ask.busy) {
          saved.error = ask.error; saved.busy = !!ask.busy;
          if (ask.error) saved.card.setError(ask.error);
          else saved.card.setBusy(saved.busy);
        }
        group.append(saved.card.node);
        list.append(group);
        continue;
      }
      const title = document.createElement('div'); title.textContent = ask.title || 'Pregunta'; group.append(title);
      const choices = document.createElement('div'); choices.className = 'choices';
      for (const option of (ask.answered ? [ask.choice] : ask.options)) {
        const button = document.createElement('button'); button.type = 'button'; button.className = 'choice';
        button.textContent = ask.answered ? 'Reintentar resolución' : option;
        button.disabled = Boolean(ask.busy);
        button.addEventListener('click', () => entry.onAnswer(ask, option)); choices.append(button);
      }
      group.append(choices);
      if (ask.error) { const error = document.createElement('div'); error.className = 'ask-error'; error.textContent = ask.error; group.append(error); }
      list.append(group);
    }
    owner.classList.toggle('has-asks', entry.asks.some(ask => !ask.resolved));
    if (list.childNodes.length) owner.append(list);
    if (restoreFocus && list.contains(restoreFocus)) restoreFocus.focus();
  }
  chip.hidden = count === 0;
  chip.textContent = `⚑ ${count}`;
  chip.setAttribute('aria-label', `${count} preguntas pendientes`);
}
function addHistory({who, text, attachments = [], asks, onAnswer, followAfterLayout = false}) {
  requireFrame();
  const item = document.createElement('div');
  item.className = 'history-item' + (who === 'user' ? ' user-history' : '');
  item.dataset.tail = 'none';
  const ns = 'http://www.w3.org/2000/svg';
  const svg = document.createElementNS(ns, 'svg');
  svg.setAttribute('class', 'balloon-bg');
  svg.setAttribute('shape-rendering', 'crispEdges');
  svg.setAttribute('aria-hidden', 'true');
  const path = document.createElementNS(ns, 'path');
  path.setAttribute('class', 'shape' + (who === 'user' ? ' user' : ''));
  svg.append(path);
  const span = document.createElement('span');
  if (who === 'user') span.textContent = text;
  else { span.innerHTML = renderMarkdown(text, attachments); bindFileLinks(span, item); }
  item.append(svg, span);
  if (typeof window !== 'undefined' && window.Attachments?.renderMessage) {
    if (who === 'user') span.textContent = window.Attachments.renderMessage(item, text, attachments);
    else if (attachments.length) window.Attachments.renderMessage(item, '', attachments);
  }
  history.append(item);
  if (asks && asks.length) attachAsks(item, asks, onAnswer);
  relayout();
  const mobileFollow = typeof window !== 'undefined' && window.__novaFollowOwnMessage;
  if (!mobileFollow) history.scrollTop = history.scrollHeight;
  resizeHistory(frame);
  if (followAfterLayout && who === 'user' && mobileFollow) mobileFollow();
  if (followAfterLayout && who === 'user' && !mobileFollow) {
    const target = history;
    requestAnimationFrame(() => { if (history === target) target.scrollTop = target.scrollHeight; });
  }
}
function bindFileLinks(span, item) {
  const open = event => {
    const link = event.target.closest?.('a.file-link');
    if (!link || !span.contains(link)) return;
    event.preventDefault();
    window.Attachments?.openMessageFile?.(item, link.dataset.file);
  };
  span.onclick = open;
  span.onkeydown = event => { if (event.key === 'Enter' || event.key === ' ') open(event); };
}
function setCurrent({text = '', streaming = false, ping = false, options = [], attachments = [], asks = [], onAnswer}) {
  requireFrame();
  if (!current.isConnected) stage.append(current);
  const span = current.querySelector(':scope > span');
  if (streaming && !currentStreaming) following = true;
  const scrollToBottom = following && (streaming || currentStreaming);
  const previousScrollTop = span.scrollTop;
  currentStreaming = Boolean(streaming);
  span.innerHTML = renderMarkdown(text, attachments);
  bindFileLinks(span, span);
  if (attachments.length && typeof window !== 'undefined' && window.Attachments?.renderMessage) window.Attachments.renderMessage(span, '', attachments);
  current.classList.toggle('streaming', Boolean(streaming));
  let sticker = current.querySelector('.burst');
  if (ping && !sticker) {
    sticker = document.createElement('div');
    sticker.className = 'burst';
    sticker.textContent = '¡PING!';
    current.prepend(sticker);
  } else if (!ping && sticker) sticker.remove();
  current.classList.toggle('has-sticker', Boolean(ping));
  let choices = current.querySelector('.choices');
  if (choices) choices.remove();
  if (options && options.length) {
    choices = document.createElement('div');
    choices.className = 'choices';
    options.forEach(option => {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = 'choice';
      button.textContent = typeof option === 'string' ? option : option.label;
      button.addEventListener('click', () => {
        const input = frame.querySelector('.composer .input');
        input.value = button.textContent === 'Decile otra cosa' ? '' : button.textContent;
        input.focus();
        relayout();
      });
      choices.append(button);
    });
    current.append(choices);
  }
  attachAsks(current, asks, onAnswer);
  relayout();
  if (scrollToBottom) span.scrollTop = span.scrollHeight;
  else span.scrollTop = previousScrollTop;
}
function clearCurrent() {
  requireFrame();
  following = true;
  currentStreaming = false;
  if (actionable.delete(current)) refreshAsks();
  current.remove();
  const overlay = frame.querySelector('.gentle-tail');
  if (overlay) overlay.hidden = true;
  relayout();
}
function resetConversation() {
  requireFrame();
  actionable.clear();
  history.replaceChildren();
  clearCurrent();
  refreshAsks();
  setState('idle');
}
function setState(state) {
  requireFrame();
  frame.classList.remove('thinking', 'speaking', 'idle');
  frame.classList.add(state);
  const status = frame.querySelector('#avatar-status');
  if (status) status.textContent = state === 'thinking' ? 'Nova está pensando' : state === 'speaking' ? 'Nova está hablando' : '';
  const thought = frame.querySelector('.thought');
  if (thought) { if (state === 'thinking') thought.removeAttribute('hidden'); else thought.setAttribute('hidden', ''); }
  relayout();
}
function setTheme(theme) {
  requireFrame();
  const gentle = theme === 'gentleman';
  frame.classList.toggle('gentle', gentle);
  character.innerHTML = art(gentle);
  character.setAttribute('aria-label', gentle ? 'Gentleman' : 'PabloGNU');
  const toggle = frame.querySelector('.toggle');
  if (toggle) toggle.setAttribute('aria-label', gentle ? 'Cambiar a PabloGNU' : 'Cambiar a Gentleman');
  const ticket = ++generation;
  relayout();
  Promise.allSettled([...character.querySelectorAll('img')].map(img => img.decode())).then(() => {
    if (ticket !== generation) return;
    relayout();
    requestAnimationFrame(() => { if (ticket === generation) relayout(); });
  });
}
function measure() {
  requireFrame();
  relayout();
  const keys = ['overlap', 'tailEyeOverlap', 'clippedText', 'textOverflowUnscrollable',
    'halfLine', 'doubleScrollbars', 'deadScrollbars', 'currentLines'];
  return Object.fromEntries(keys.map(key => [key, Number(frame.dataset[key] || 0)]));
}
window.Comic = {balloonPath, init, addHistory, setCurrent, clearCurrent, resetConversation, setState, setTheme, relayout, measure, shouldFollow, slotFor, balloonRect, renderMarkdown, refreshAsks, navigateQuestions, thoughtRect};

})();
