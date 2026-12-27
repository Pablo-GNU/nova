import { test } from 'node:test';
import assert from 'node:assert/strict';
import {
  mkdtemp, mkdir, writeFile, rm, symlink, access, realpath, readdir,
} from 'node:fs/promises';
import { homedir, tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { spawn } from 'node:child_process';
import { createInterface } from 'node:readline';
import { once } from 'node:events';

const helper = resolve('crates/nova-core/brain/provider-login.mjs');

async function fixture(t, source) {
  const home = await mkdtemp(join(tmpdir(), 'nova-provider-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const pkg = join(home, '.gentle-shell/current/node_modules/@earendil-works/pi-coding-agent');
  await mkdir(pkg, { recursive: true });
  const manifest = '{"type":"module","exports":{".":{"import":"./index.js"}}}';
  await writeFile(join(pkg, 'package.json'), manifest);
  await writeFile(join(pkg, 'index.js'), source);
  return home;
}

function launch(home, t) {
  const child = spawn(process.execPath, [helper], {
    env: { HOME: home, PATH: process.env.PATH },
    stdio: ['pipe', 'pipe', 'pipe'],
  });
  t.after(() => child.kill());
  const lines = createInterface({ input: child.stdout })[Symbol.asyncIterator]();
  let errors = '';
  child.stderr.on('data', chunk => { errors += chunk; });
  return { child, lines, errors: () => errors };
}

function send(child, value) {
  child.stdin.write(`${JSON.stringify(value)}\n`);
}

async function next(lines) {
  const result = await lines.next();
  assert.equal(result.done, false);
  return JSON.parse(result.value);
}

test('unsupported runtime fails closed', async t => {
  const home = await fixture(t, 'export const ModelRuntime = {};');
  const { child, lines } = launch(home, t);
  send(child, { command: 'list' });
  assert.deepEqual(await next(lines), { event: 'failed', kind: 'unsupported' });
  child.stdin.end();
});

test('list and login do not emit answered secrets or provider errors', async t => {
  const source = `import { writeSync } from 'node:fs';
  export class ModelRuntime {
    static async create() { return new ModelRuntime(); }
    getProviders() { return [{ id: 'maple', name: 'Maple',
      auth: { oauth: {}, apiKey: { login() {} } } }]; }
    async listCredentials() { return [{ providerId: 'maple', type: 'api_key' }]; }
    async login(id, type, interaction) {
      const answer = await interaction.prompt({ type: 'secret', message: 'secret' });
      console.log(answer);
      console.error(answer);
      writeSync(1, answer + '\\n');
      writeSync(2, answer + '\\n');
      throw Error(answer);
    }
    async logout() {}
  }`;
  const home = await fixture(t, source);
  const { child, lines, errors } = launch(home, t);
  send(child, { command: 'list' });
  assert.deepEqual(await next(lines), { event: 'list', providers: [
    { id: 'maple', name: 'Maple', oauth: true, api_key: true, connected: true },
  ] });
  send(child, { command: 'login', provider: 'maple', method: 'api_key' });
  const prompt = await next(lines);
  assert.equal(prompt.event, 'prompt');
  send(child, { command: 'answer', id: prompt.id, value: 'Magnet-distinctive-secret' });
  const failed = await next(lines);
  assert.deepEqual(failed, { event: 'failed', kind: 'login' });
  assert.equal(JSON.stringify(failed).includes('Magnet-distinctive-secret'), false);
  assert.equal(errors().includes('Magnet-distinctive-secret'), false);
  child.stdin.end();
});

test('cancel aborts a pending login and refuses command keys', async t => {
  const source = `export class ModelRuntime {
    static async create() { return new ModelRuntime(); }
    getProviders() { return []; }
    async listCredentials() { return []; }
    async login(id, type, interaction) {
      await interaction.prompt({ type: 'secret' });
    }
    async logout() {}
  }`;
  const home = await fixture(t, source);
  const { child, lines } = launch(home, t);
  send(child, { command: 'login', provider: 'maple', method: 'api_key' });
  const prompt = await next(lines);
  send(child, { command: 'answer', id: prompt.id, value: '!Magnet' });
  assert.deepEqual(await next(lines), { event: 'failed', kind: 'invalid' });
  send(child, { command: 'cancel' });
  assert.deepEqual(await next(lines), { event: 'failed', kind: 'cancelled' });
  child.stdin.end();
});

test('cancel terminates even when runtime creation hangs', async t => {
  const source = `export class ModelRuntime {
    static async create() { return new Promise(() => {}); }
  }`;
  const home = await fixture(t, source);
  const { child, lines } = launch(home, t);
  const exited = once(child, 'exit');
  send(child, { command: 'login', provider: 'maple', method: 'oauth' });
  send(child, { command: 'cancel' });
  const result = await Promise.race([
    next(lines),
    new Promise((_, reject) => setTimeout(() => reject(Error('cancel timed out')), 1000)),
  ]);
  assert.deepEqual(result, { event: 'failed', kind: 'cancelled' });
  const [code] = await exited;
  assert.equal(code, 0);
});

test('provider events cannot echo a secret answer', async t => {
  const source = `export class ModelRuntime {
    static async create() { return new ModelRuntime(); }
    getProviders() { return []; }
    async listCredentials() { return []; }
    async login(id, type, interaction) {
      const answer = await interaction.prompt({ type: 'secret' });
      const url = 'https://example.com/' + encodeURIComponent(answer);
      interaction.notify({ type: 'auth_url', url });
    }
    async logout() {}
  }`;
  const home = await fixture(t, source);
  const { child, lines, errors } = launch(home, t);
  send(child, { command: 'login', provider: 'maple', method: 'oauth' });
  const prompt = await next(lines);
  send(child, { command: 'answer', id: prompt.id, value: 'Magnet Distinctive' });
  const event = await next(lines);
  assert.equal(JSON.stringify(event).includes('Magnet%20Distinctive'), false);
  assert.equal(errors().includes('Magnet Distinctive'), false);
  child.stdin.end();
});

test('secret and manual-code redaction uses the eight-character boundary', async t => {
  for (const [type, value, blocked] of [
    ['secret', 'Maple12', false], ['secret', 'Maple123', true],
    ['manual_code', 'Magnet12', true], ['secret', 'éééééééé', true],
  ]) {
    const source = `export class ModelRuntime {
      static async create() { return new ModelRuntime(); }
      getProviders() { return []; }
      async listCredentials() { return []; }
      async login(id, method, interaction) {
        const answer = await interaction.prompt({ type: '${type}' });
        interaction.notify({ type: 'auth_url', url: 'https://example.com/' +
          encodeURIComponent(answer) });
      }
      async logout() {}
    }`;
    const home = await fixture(t, source);
    const { child, lines } = launch(home, t);
    send(child, { command: 'login', provider: 'maple', method: 'oauth' });
    const prompt = await next(lines);
    send(child, { command: 'answer', id: prompt.id, value });
    const event = await next(lines);
    assert.equal(event.event, blocked ? 'failed' : 'page');
    if (blocked) assert.equal(event.kind, 'invalid');
    child.stdin.end();
  }
});

test('text and select answers may appear in a later URL', async t => {
  const source = `export class ModelRuntime {
    static async create() { return new ModelRuntime(); }
    getProviders() { return []; }
    async listCredentials() { return []; }
    async login(id, type, interaction) {
      const text = await interaction.prompt({ type: 'text' });
      const choice = await interaction.prompt({ type: 'select',
        options: [{ id: 'maple-choice', label: 'Maple' }] });
      interaction.notify({ type: 'auth_url', url: 'https://' + text + '/' + choice });
    }
    async logout() {}
  }`;
  const home = await fixture(t, source);
  const { child, lines } = launch(home, t);
  send(child, { command: 'login', provider: 'maple', method: 'oauth' });
  let prompt = await next(lines);
  send(child, { command: 'answer', id: prompt.id, value: 'maple.example' });
  prompt = await next(lines);
  send(child, { command: 'answer', id: prompt.id, value: 'maple-choice' });
  assert.deepEqual(await next(lines), {
    event: 'page', url: 'https://maple.example/maple-choice',
  });
  assert.deepEqual(await next(lines), { event: 'done', restart_required: true });
  child.stdin.end();
});

test('withdrawn prompt ignores a late answer', async t => {
  const source = `export class ModelRuntime {
    static async create() { return new ModelRuntime(); }
    getProviders() { return []; }
    async listCredentials() { return []; }
    async login(id, type, interaction) {
      const c = new AbortController();
      const first = interaction.prompt({ type: 'text', signal: c.signal }).catch(() => {});
      setTimeout(() => c.abort(), 20);
      await first;
      await interaction.prompt({ type: 'text' });
    }
    async logout() {}
  }`;
  const home = await fixture(t, source);
  const { child, lines } = launch(home, t);
  send(child, { command: 'login', provider: 'maple', method: 'oauth' });
  const first = await next(lines);
  assert.deepEqual(await next(lines), { event: 'withdrawn', id: first.id });
  const second = await next(lines);
  send(child, { command: 'answer', id: first.id, value: 'Maple' });
  send(child, { command: 'answer', id: second.id, value: 'Magnet' });
  assert.deepEqual(await next(lines), { event: 'done', restart_required: true });
  child.stdin.end();
});

test('malformed lines are rejected, logout succeeds and EOF ends the helper', async t => {
  const source = `export class ModelRuntime {
    static async create() { return new ModelRuntime(); }
    getProviders() { return []; }
    async listCredentials() { return []; }
    async login() {}
    async logout() {}
  }`;
  const home = await fixture(t, source);
  const { child, lines } = launch(home, t);
  child.stdin.write('{\n');
  assert.deepEqual(await next(lines), { event: 'failed', kind: 'invalid' });
  send(child, { command: 'logout', provider: 'maple' });
  assert.deepEqual(await next(lines), { event: 'done', restart_required: true });
  const exited = once(child, 'exit');
  child.stdin.end();
  const [code] = await exited;
  assert.equal(code, 0);
});

test('invalid page or device code fails immediately', async t => {
  for (const event of [
    { type: 'auth_url', url: 'http://example.com' },
    { type: 'auth_url', url: 'https://maple@example.com' },
    { type: 'device_code', verificationUri: 'https://example.com', userCode: 'Maple!' },
    { type: 'device_code', verificationUri: 'http://example.com', userCode: 'ABCD-1234' },
  ]) {
    const source = `export class ModelRuntime {
      static async create() { return new ModelRuntime(); }
      getProviders() { return []; }
      async listCredentials() { return []; }
      async login(id, type, interaction) { interaction.notify(${JSON.stringify(event)}); }
      async logout() {}
    }`;
    const home = await fixture(t, source);
    const { child, lines } = launch(home, t);
    send(child, { command: 'login', provider: 'maple', method: 'oauth' });
    assert.deepEqual(await next(lines), { event: 'failed', kind: 'invalid' });
    child.stdin.end();
  }
});

test('locates the current pnpm package or reports it absent', async t => {
  const home = await mkdtemp(join(tmpdir(), 'nova-provider-locator-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  assert.equal(await findRealPackage(home), undefined);
  const store = join(home, '.gentle-shell/current/node_modules/.pnpm');
  const pkg = join(store, '@earendil-works+pi-coding-agent@9.9.9_other',
    'node_modules/@earendil-works/pi-coding-agent');
  await mkdir(pkg, { recursive: true });
  assert.equal(await findRealPackage(home), pkg);
});

async function findRealPackage(home = homedir()) {
  try {
    const current = await realpath(join(home, '.gentle-shell/current'));
    const store = join(current, 'node_modules/.pnpm');
    const entries = (await readdir(store)).sort();
    for (const entry of entries) {
      if (!entry.startsWith('@earendil-works+pi-coding-agent@')) continue;
      const pkg = join(store, entry, 'node_modules/@earendil-works/pi-coding-agent');
      try {
        await access(pkg);
        return await realpath(pkg);
      } catch (error) {
        if (error.code !== 'ENOENT') throw error;
      }
    }
  } catch (error) {
    if (error.code !== 'ENOENT') throw error;
  }
  return undefined;
}

test('real runtime lists providers in an empty home without credentials', async t => {
  const realPackage = await findRealPackage();
  if (!realPackage) {
    t.skip('current Pi package is absent');
    return;
  }
  const home = await mkdtemp(join(tmpdir(), 'nova-provider-real-'));
  t.after(() => rm(home, { recursive: true, force: true }));
  const scope = join(home, '.gentle-shell/current/node_modules/@earendil-works');
  await mkdir(scope, { recursive: true });
  await symlink(realPackage, join(scope, 'pi-coding-agent'));
  const { child, lines } = launch(home, t);
  send(child, { command: 'list' });
  const result = await next(lines);
  assert.equal(result.event, 'list');
  assert.ok(result.providers.length > 0);
  for (const provider of result.providers) {
    assert.equal(typeof provider.id, 'string');
    assert.equal(typeof provider.name, 'string');
    assert.equal(typeof provider.oauth, 'boolean');
    assert.equal(typeof provider.api_key, 'boolean');
    assert.equal(provider.connected, false);
  }
  child.stdin.end();
});
