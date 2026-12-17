const assert=require('node:assert/strict');
const fs=require('node:fs'),zlib=require('node:zlib');
const {avatarGeometry}=require('../dist/avatar.js');
// Decode the RGBA asset, including PNG row filters, rather than assuming eye positions.
const png=fs.readFileSync('apps/nova-control/dist/assets/gentleman-eyes.png');
const width=png.readUInt32BE(16),height=png.readUInt32BE(20);
assert.equal(png[24],8);assert.equal(png[25],6);assert.equal(png[28],0);
let chunks=[];for(let p=8;p<png.length;){const n=png.readUInt32BE(p),type=png.toString('ascii',p+4,p+8);if(type==='IDAT')chunks.push(png.subarray(p+8,p+8+n));p+=n+12;}
const raw=zlib.inflateSync(Buffer.concat(chunks)),stride=width*4,rows=[];let previous=Buffer.alloc(stride);
for(let y=0;y<height;y++){
 const filter=raw[y*(stride+1)],row=Buffer.from(raw.subarray(y*(stride+1)+1,(y+1)*(stride+1)));
 for(let x=0;x<stride;x++){const left=x>=4?row[x-4]:0,up=previous[x],upperLeft=x>=4?previous[x-4]:0,p=left+up-upperLeft,pa=Math.abs(p-left),pb=Math.abs(p-up),pc=Math.abs(p-upperLeft);const predictor=[0,left,up,Math.floor((left+up)/2),pa<=pb&&pa<=pc?left:pb<=pc?up:upperLeft][filter];assert.notEqual(predictor,undefined);row[x]=(row[x]+predictor)&255;}
 rows.push(row);previous=row;
}
function separated(a,b){return a.x+a.width+12<=b.x||b.x+b.width+12<=a.x||a.y+a.height+12<=b.y||b.y+b.height+12<=a.y}
for(const viewport of [[509,420],[1280,720]]) for(const character of ['linux-1','gentleman']){
 const {balloon,slot,badge,icon,tip,tail}=avatarGeometry(...viewport,character);
 assert(separated(balloon,slot));assert(separated(balloon,badge));assert(balloon.width<=320);
 assert.equal(balloon.x+balloon.width,slot.x+slot.width);
 const gap=slot.y-(balloon.y+balloon.height);
 assert(gap>=28&&gap<=36); assert(slot.y-tip.y>=4&&slot.y-tip.y<=8);
 assert(tail.width>=36&&tail.height<=40); assert(tail.y+tail.height<=slot.y);
 assert(separated(tail,badge));assert(separated(tail,icon));
 assert(badge.x>=slot.x+slot.width*.7&&icon.x>=slot.x+slot.width*.7);
 assert(Math.abs(tip.x-(slot.x+80))<2);
 if(character==='gentleman'){
  const scale=Math.min(slot.width/width,slot.height/height), imageX=slot.x+(slot.width-width*scale)/2,imageY=slot.y+(slot.height-height*scale)/2;
  assert(tip.y<imageY,'tip lies above the eye image');
  const x=Math.round((tip.x-imageX)/scale),y=69;
  assert.equal(rows[y][x*4+3],0,'tip is in transparent gap');
  let left=x-1,right=x+1;while(left>=0&&rows[y][left*4+3]<32)left--;while(right<width&&rows[y][right*4+3]<32)right++;
  assert(left>=0&&right<width,'opaque eyes flank tip');
  assert(Math.min(x-left,right-x)*scale<=8,'tip approaches an eye within 8px');
 }
}
const {contentSize}=require('../dist/avatar.js');
assert.deepEqual(contentSize(false,false,150),{width:180,height:190});
assert.deepEqual(contentSize(false,false,150,true),{width:180,height:190});
assert.deepEqual(contentSize(true,false,150),{width:340,height:362});
assert.deepEqual(contentSize(true,false,999),{width:340,height:480});
assert.deepEqual(contentSize(false,true,150),{width:180,height:264});
console.log('avatar geometry and measured eye gap passed');
