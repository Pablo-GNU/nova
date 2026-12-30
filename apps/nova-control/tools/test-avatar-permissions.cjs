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
const schedules = ['schedule_list', 'schedule_upsert', 'schedule_delete', 'schedule_enable', 'schedule_run_now', 'schedule_runs'];
const email = ['email_accounts', 'email_upsert', 'email_delete', 'email_test'];
const mcp = ['mcp_list', 'mcp_upsert', 'mcp_delete', 'mcp_test'];
const secrets = ['secret_list', 'secret_upsert', 'secret_delete'];
const files = ['files_pick', 'file_send', 'file_save_as', 'attachment_preview', 'files_received', 'files_outgoing', 'file_delete', 'files_targets', 'files_sessions'];
const main = JSON.parse(fs.readFileSync(path.join(root, 'capabilities/default.json')));
const avatar = JSON.parse(fs.readFileSync(path.join(root, 'capabilities/avatar.json')));
assert(main.permissions.includes('main-commands'));
assert(main.permissions.includes('deep-link:default'));
assert(!main.permissions.includes('dialog:allow-open'));
assert(main.permissions.some(p => p.identifier === 'opener:allow-open-path' && JSON.stringify(p.allow) === JSON.stringify([{path:'$APPDATA/files/**'}, {path:'$APPLOCALDATA/files/**'}])));
const config = JSON.parse(fs.readFileSync(path.join(root, 'tauri.conf.json')));
assert(config.app.security.csp.includes('frame-src asset: http://asset.localhost'));
assert(config.app.security.csp.includes("object-src 'none'"));
assert.deepEqual(config.app.security.assetProtocol, {enable:true, scope:['$APPDATA/files/**', '$APPLOCALDATA/files/**']});
assert(!avatar.permissions.some(permission => permission.startsWith('deep-link:')));
assert.deepEqual(avatar.windows, ['avatar']);
assert.deepEqual(avatar.permissions, ['core:event:allow-listen', 'core:window:allow-start-dragging', 'avatar-commands']);
assert.deepEqual(commands('main-commands').sort(), ['attention_list','attention_answer','attention_dismiss','desktop_answer','desktop_dequeue','desktop_stop','desktop_snapshot','bridge_snapshot','conversation_list','conversation_new','conversation_switch','chat_send','chat_cancel','answer_ask','resolve_ask','presence','settings_get','settings_set_core_alternative','settings_set_widget','settings_set_autostart','settings_set_voice','settings_set_voice_input','settings_set_voice_output','voice_devices','voice_test_tone','voice_test_microphone','persona_get','persona_set','location_get','location_set','style_get','style_set','quiet_get','quiet_set','quiet_schedule_save','quiet_schedule_remove','brain_options_get','brain_model_set','voice_listen_start','voice_listen_stop','voice_listen_cancel', ...schedules, ...email, ...mcp, ...secrets, ...files].sort());
for (const command of secrets) assert(!commands('avatar-commands').includes(command));
assert.deepEqual(commands('avatar-commands').sort(), ['attention_list','attention_answer','attention_dismiss','bridge_snapshot','chat_send','answer_ask','resolve_ask','avatar_resize','avatar_open_main'].sort());
const read = file => fs.readFileSync(path.join(root, file), 'utf8');
const names = (source, pattern) => [...new Set([...source.matchAll(pattern)].map(m => m[1]))].sort();
const bridge = read('src/bridge.rs');
const subscriptions = read('../../../crates/nova-control-bridge/src/subscribe.rs').split('#[cfg(test)]')[0];
assert.equal((subscriptions.match(/"secrets-changed"/g) || []).length, 1);
assert.match(subscriptions, /runtime\.spawn\(async move \{\s*(?:\/\/[^\n]*\n\s*)?while secrets\.changed\(\)\.await\.is_ok\(\) \{\s*let snapshot = secrets\.borrow_and_update\(\)\.clone\(\);\s*publish\(&secret_session,\s*"secrets-changed",\s*json!\(\{\s*"supported":\s*snapshot\.supported,\s*"secrets":\s*snapshot\.secrets\s*\}\)\);\s*\}\s*\}\)\.abort_handle\(\)/);
assert.match(bridge, /pub async fn attachment_preview[\s\S]*?attachment_cached\(&path,\s*&files_dir\(&app\)\?\.join\("cache"\)\)/);
assert.match(read('../../../crates/nova-control-bridge/src/files.rs'), /name == "enviados"\s*\|\|\s*name == "cache"/);
const handlers = read('src/lib.rs').split('generate_handler![')[1].split(']')[0];
assert.deepEqual(commands('main-commands').sort(), names(handlers, /(?:bridge|voice)::(\w+)/g));
for (const [page, cap, label] of [['index', main, 'main'], ['avatar', avatar, 'avatar']]) {
  const scripts = names(read(`../dist/${page}.html`), /script [^>]*src="([^"]+)"/g);
  const js = scripts.map(file => read(`../dist/${file}`)).join('\n');
  assert.deepEqual(commands(`${label}-commands`).sort(), [...new Set(names(js, /(?:invoke|change|voiceCommand)\((?:['"](\w+)['"])/g).concat(label === 'main' ? ['quiet_get','quiet_set','quiet_schedule_save','quiet_schedule_remove'].concat(names(js, /\?\s*['"](files_received)['"]\s*:\s*['"]files_outgoing['"]/g), names(js, /\?\s*['"]files_received['"]\s*:\s*['"](files_outgoing)['"]/g)) : []))].sort());
  assert.deepEqual(cap.windows, [label]);
  assert(!cap.webviews && !cap.remote);
}
console.log('main and avatar capability command allowlists passed');
