const assert = require('node:assert/strict');
const {gesture} = require('../dist/avatar-gesture.js');
for (const [input, expected] of [
  [{}, 'idle'], [{pending:true}, 'thinking'], [{running:true}, 'thinking'],
  [{running:true,text:true}, 'speaking'], [{running:true,text:true,tool:true}, 'thinking'],
  [{running:true,tool:true,audio:true}, 'speaking'], [{audio:true}, 'speaking'],
  [{pending:true,attention:true}, 'attention'], [{audio:true,error:true}, 'idle'],
  [{running:true,text:false}, 'thinking'], [{running:false,text:true}, 'idle']
]) assert.equal(gesture(input), expected, JSON.stringify(input));
console.log('gesture priority passed');
