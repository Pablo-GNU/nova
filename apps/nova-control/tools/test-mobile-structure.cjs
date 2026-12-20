const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const root = path.join(__dirname, '../src-tauri');
const read = file => fs.readFileSync(path.join(root, file), 'utf8');
const base = JSON.parse(read('tauri.conf.json'));
assert.deepEqual(base.app.windows.map(window => window.label), ['main']);
assert.equal(base.bundle.iOS.minimumSystemVersion, '13.0');
for (const platform of ['windows', 'linux', 'macos']) {
  const config = JSON.parse(read(`tauri.${platform}.conf.json`));
  assert.deepEqual(config.app.windows.map(window => window.label), ['main', 'avatar']);
}
const avatar = JSON.parse(read('capabilities/avatar.json'));
assert.deepEqual(avatar.platforms, ['windows', 'linux', 'macOS']);
const plist = read('Info.ios.plist');
assert.match(plist, /<key>NSMicrophoneUsageDescription<\/key>\s*<string>Nova usa el micrófono para que puedas hablarle\.<\/string>/);
assert.match(plist, /<key>NSLocalNetworkUsageDescription<\/key>\s*<string>Nova se conecta a tu core en la red local\.<\/string>/);
console.log('mobile configuration and desktop window separation passed');
