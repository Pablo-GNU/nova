const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const root = path.join(__dirname, '../src-tauri');
const manifest = fs.readFileSync(path.join(root, 'permissions/commands.toml'), 'utf8');
function commands(id) {
  const section = manifest.split('[[permission]]').find(s => s.includes(`identifier = "${id}"`));
  assert(section, `missing ${id}`);
  return JSON.parse(section.match(/commands\.allow = (\[.*\])/)[1]);
}
const main = JSON.parse(fs.readFileSync(path.join(root, 'capabilities/default.json')));
const avatar = JSON.parse(fs.readFileSync(path.join(root, 'capabilities/avatar.json')));
assert(main.permissions.includes('main-commands'));
assert.deepEqual(avatar.windows, ['avatar']);
assert.deepEqual(avatar.permissions, ['core:event:allow-listen', 'avatar-commands']);
assert.deepEqual(commands('main-commands').sort(), ['bridge_snapshot','conversation_list','conversation_new','conversation_switch','chat_send','chat_cancel','answer_ask','resolve_ask','presence'].sort());
assert.deepEqual(commands('avatar-commands').sort(), ['bridge_snapshot','chat_send','answer_ask','resolve_ask'].sort());
console.log('main and avatar capability command allowlists passed');
