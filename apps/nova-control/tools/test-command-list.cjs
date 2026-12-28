'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const root = path.resolve(__dirname, '../../..');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');
const handlerText = read('apps/nova-control/src-tauri/src/lib.rs')
  .split('generate_handler![')[1].split(']')[0];
const handlers = handlerText.split(',').map(s => s.trim().split('::').pop()).filter(Boolean);
const commandText = read('crates/nova-control-bridge/src/commands.rs')
  .split('pub const COMMANDS: &[&str] = &[')[1].split('];')[0];
const commands = [...commandText.matchAll(/"(\w+)"/g)].map(m => m[1]);
const sessionSource = read('crates/nova-control-bridge/src/session_commands.rs');
const sessionText = sessionSource.split('pub const SESSION_COMMANDS: &[&str] = &[')[1].split('];')[0];
const sessions = [...sessionText.matchAll(/"(\w+)"/g)].map(m => m[1]);
const sessionArms = [...sessionSource.split('pub async fn call_session(')[1]
  .split('#[cfg(test)]')[0].matchAll(/^\s*"(\w+)"\s*=>/gm)].map(m => m[1]);
const dispatch = read('crates/nova-control-bridge/src/commands.rs')
  .split('pub async fn call(')[1].split('#[cfg(test)]')[0];
const arms = [...dispatch.matchAll(/^\s*"(\w+)"\s*=>/gm)].map(m => m[1]);
// Commands not yet dispatched need session state, or are native device operations.
const other = {
  files_pick: ['device', 'native picker'],
  file_save_as: ['device', 'native save dialog'],
  settings_set_core_alternative: ['device', 'endpoint is configured by the device'],
  settings_set_widget: ['device', 'native widget'],
  settings_set_autostart: ['device', 'native autostart'],
  voice_devices: ['device', 'audio devices'],
  voice_test_tone: ['device', 'audio output'],
  voice_test_microphone: ['device', 'audio input'],
  settings_set_voice_input: ['device', 'audio input selection'],
  settings_set_voice_output: ['device', 'audio output selection'],
  avatar_resize: ['device', 'native window'],
  avatar_open_main: ['device', 'native window'],
};
const browser = {
  begin_upload: ['browser', 'browser upload initialization'],
  append_upload: ['browser', 'browser upload data'],
  finish_upload: ['browser', 'browser upload completion'],
  voice_play_done: ['browser', 'browser playback completion'],
  push_key: ['browser', 'browser push key'],
  push_subscribe: ['browser', 'browser push subscription'],
  push_unsubscribe: ['browser', 'browser push removal'],
};
const distinct = list => [...new Set(list)].sort();
assert.equal(distinct(handlers).length, handlers.length, 'duplicate handler');
assert.equal(distinct(commands).length, commands.length, 'duplicate command');
assert.deepEqual(distinct(arms), distinct(commands), 'dispatcher arms differ from COMMANDS');
assert.equal(distinct(sessions).length, sessions.length, 'duplicate session command');
assert.deepEqual(distinct(sessionArms), distinct(sessions), 'session arms differ');
for (const name of sessions) assert(!commands.includes(name), `duplicate classification: ${name}`);
for (const [name, [kind, reason]] of Object.entries(other)) {
  assert(['session', 'device'].includes(kind), name);
  assert(reason, name);
  assert(!commands.includes(name) && !sessions.includes(name), `duplicate classification: ${name}`);
}
for (const [name, [kind, reason]] of Object.entries(browser)) {
  assert.equal(kind, 'browser');
  assert(reason, name);
  assert(sessions.includes(name), `browser command is not dispatched: ${name}`);
  assert(!handlers.includes(name), `browser command registered natively: ${name}`);
}
assert.deepEqual(distinct([...commands, ...sessions.filter(name => !browser[name]),
  ...Object.keys(other)]), distinct(handlers));
const dist = path.join(root, 'apps/nova-control/dist');
const js = fs.readdirSync(dist).filter(f => f.endsWith('.js'))
  .map(f => fs.readFileSync(path.join(dist, f), 'utf8')).join('\n');
const invoked = distinct([...js.matchAll(/\b(?:invoke|change|voiceCommand)\(\s*['"](\w+)['"]/g)]
  .map(m => m[1]));
for (const name of invoked) assert(handlers.includes(name), `unregistered invoke: ${name}`);
console.log(`invoke: ${invoked.length}; handlers: ${handlers.length}; COMMANDS: ${commands.length}; SESSION_COMMANDS: ${sessions.length}`);
