(function (root, factory) {
  const fileKind = factory();
  if (typeof module === 'object' && module.exports) module.exports = fileKind;
  if (root) root.fileKind = fileKind;
})(typeof window === 'undefined' ? null : window, function () {
  return function fileKind(name, mime) {
    const ext = (/\.([^.]+)$/.exec(name || '')?.[1] || '').toLowerCase();
    const type = String(mime || '').toLowerCase().split(';')[0].trim();
    const generic = !type || type === 'application/octet-stream';
    return type.startsWith('image/') || (generic && ['png','jpg','jpeg','gif','webp'].includes(ext)) ? 'image' : ext === 'pdf' ? 'pdf' :
      ['doc','docx','odt','rtf'].includes(ext) ? 'word' : ['xls','xlsx','ods'].includes(ext) ? 'excel' :
      ['ppt','pptx','odp'].includes(ext) ? 'powerpoint' : 'other';
  };
});
