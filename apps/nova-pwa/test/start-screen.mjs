import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const contract = JSON.parse(readFileSync(new URL('./start-screen.json', import.meta.url)));
const app = readFileSync(new URL('../../nova-control/dist/app.js', import.meta.url), 'utf8');

test('screen state events and snapshot keys match the gateway contract', () => {
  const init = app.slice(app.indexOf('async function init()'));
  const eventPattern = /listen\('([^']+)', event => \{\s*\w+Events\+\+;\s*(\w+)\(event\.payload\)/g;
  const handlers = [...init.matchAll(eventPattern)];
  const screenEvents = handlers.map(match => match[1]).sort();
  const snapshotPattern = /snapshot(?:\.([\w-]+)|\['([^']+)'\])\)\s*(\w+)\(snapshot/g;
  const snapshotKeys = [...init.matchAll(snapshotPattern)]
    .map(match => match[1] || match[2]).sort();
  assert.deepEqual(screenEvents, [...contract].sort());
  assert.deepEqual(snapshotKeys, [...contract].sort());
  const pairingPattern = /panel\.hidden = !value\.active;\s*frame\.hidden = value\.active;/;
  assert.match(app, pairingPattern);
});
