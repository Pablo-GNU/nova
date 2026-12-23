const assert = require('node:assert/strict');
const fileKind = require('../dist/file-kind.js');
for (const [name,mime,kind] of [
  ['a.png','application/octet-stream','image'], ['a.PNG','','image'],
  ['a.PDF','application/pdf','pdf'], ['a.docx','','word'], ['a.XLSX','','excel'],
  ['a.ppt','','powerpoint'], ['a.txt','image/png','image'], ['a.png','image/png','image'], ['a.txt','text/plain','other']
]) assert.equal(fileKind(name,mime),kind,`${name} ${mime}`);
console.log('shared file kind classification passed');
