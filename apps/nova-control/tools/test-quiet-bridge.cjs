const {test} = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const root = path.join(__dirname, '../src-tauri');

test('quiet bridge exposes commands and resynchronizes changes', () => {
  const bridge = fs.readFileSync(path.join(root, 'src/bridge.rs'), 'utf8');
  const lib = fs.readFileSync(path.join(root, 'src/lib.rs'), 'utf8');
  const permissions = fs.readFileSync(path.join(root, 'permissions/commands.toml'), 'utf8');
  for (const name of ['quiet_get', 'quiet_set', 'quiet_schedule_save', 'quiet_schedule_remove']) {
    assert.match(bridge, new RegExp(`pub async fn ${name}\\(`));
    assert.match(lib, new RegExp(`bridge::${name},`));
    assert.ok(permissions.includes(`"${name}"`));
  }
  assert.match(bridge, /subscribe_quiet\(\)/);
  assert.match(bridge, /resync_quiet\(&handle, &connected_client\)\.await/);
  assert.match(fs.readFileSync(path.join(root, '../../../crates/nova-control-bridge/src/subscribe.rs'), 'utf8'), /"quiet-changed"/);
});
