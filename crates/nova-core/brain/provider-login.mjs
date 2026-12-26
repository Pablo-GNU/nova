// Provider login bridge. Never write provider errors or answers to stdout or stderr.
import fs from 'node:fs';
import { readFile } from 'node:fs/promises';
import { syncBuiltinESMExports } from 'node:module';
import { join, resolve, sep } from 'node:path';
import { pathToFileURL } from 'node:url';
import { createHash, randomUUID } from 'node:crypto';

const writeOutput = process.stdout.write.bind(process.stdout);
const discard = (...args) => {
  const callback = args.find(value => typeof value === 'function');
  if (callback) queueMicrotask(callback);
  return true;
};
process.stdout.write = discard;
process.stderr.write = discard;
const writeSync = fs.writeSync;
fs.writeSync = (fd, data, ...args) => {
  if (fd !== 1 && fd !== 2) return writeSync(fd, data, ...args);
  if (typeof data === 'string') return Buffer.byteLength(data, args[1] || 'utf8');
  return args[1] ?? data.byteLength - (args[0] ?? 0);
};
syncBuiltinESMExports();

const MAX_LINE = 16384;
const MAX_OUTPUT = 16384;
const timer = setTimeout(() => process.exit(0), 15 * 60 * 1000);
timer.unref();
let runtime;
let busy = false;
let controller;
let pending;
let input = Buffer.alloc(0);
let answers = [];
let withdrawn = new Set();
let unsafeOutput = false;

function remember(value) {
  for (const form of [value, encodeURIComponent(value)]) {
    const bytes = Buffer.from(form);
    if (bytes.length <= 4096) {
      answers.push({ size: bytes.length, hash: createHash('sha256').update(bytes).digest('hex') });
    }
    bytes.fill(0);
  }
}

function contains(value) {
  if (typeof value !== 'string') {
    return value && typeof value === 'object' && Object.values(value).some(contains);
  }
  const bytes = Buffer.from(value);
  const matched = bytes.length > 4096 || answers.some(({ size, hash }) => {
    for (let i = 0; i + size <= bytes.length; i++) {
      if (createHash('sha256').update(bytes.subarray(i, i + size)).digest('hex') === hash) {
        return true;
      }
    }
    return false;
  });
  bytes.fill(0);
  return matched;
}

function emit(value) {
  if (unsafeOutput) return;
  const dynamic = Object.fromEntries(Object.entries(value).filter(([key]) =>
    !['event', 'kind', 'type'].includes(key)));
  if (answers.length && contains(dynamic)) {
    unsafeOutput = true;
    controller?.abort();
    writeOutput('{"event":"failed","kind":"invalid"}\n');
    return;
  }
  const line = JSON.stringify(value);
  if (Buffer.byteLength(line) <= MAX_OUTPUT) writeOutput(`${line}\n`);
  else writeOutput('{"event":"failed","kind":"oversized"}\n');
}

function safeUrl(value) {
  try {
    const url = new URL(value);
    if (url.protocol !== 'https:' || url.username || url.password || url.href.length > 4096) {
      return undefined;
    }
    return url.href;
  } catch {
    return undefined;
  }
}

async function getRuntime() {
  if (runtime) return runtime;
  try {
    const root = join(process.env.HOME, '.gentle-shell/current/node_modules',
      '@earendil-works/pi-coding-agent');
    const manifest = JSON.parse(await readFile(join(root, 'package.json'), 'utf8'));
    const exported = manifest.exports?.['.'];
    const target = typeof exported === 'string' ? exported : exported?.import;
    if (typeof target !== 'string' || !target.startsWith('./')) throw Error();
    const entry = resolve(root, target);
    if (!entry.startsWith(`${root}${sep}`)) throw Error();
    const module = await import(pathToFileURL(entry).href);
    if (typeof module.ModelRuntime?.create !== 'function') throw Error();
    const candidate = await module.ModelRuntime.create({ refreshOnCreate: false });
    for (const name of ['getProviders', 'listCredentials', 'login', 'logout']) {
      if (typeof candidate?.[name] !== 'function') throw Error();
    }
    runtime = candidate;
    return candidate;
  } catch {
    throw Error('unsupported');
  }
}

function ask(prompt) {
  if (pending) throw Error();
  const id = randomUUID();
  const type = ['text', 'select', 'manual_code', 'secret'].includes(prompt.type)
    ? prompt.type : 'text';
  const options = type === 'select' && Array.isArray(prompt.options)
    ? prompt.options.slice(0, 40).filter(option =>
      typeof option.id === 'string' && typeof option.label === 'string').map(option => ({
      id: option.id.slice(0, 128),
      label: option.label.slice(0, 128),
    })) : undefined;
  emit({ event: 'prompt', id, type, options });
  return new Promise((resolve, reject) => {
    pending = { id, type, resolve, reject };
    const signal = prompt.signal;
    const abort = () => {
      if (pending?.id === id) {
        pending = undefined;
        withdrawn.add(id);
        emit({ event: 'withdrawn', id });
        reject(Error());
      }
    };
    if (signal?.aborted) abort();
    else if (signal) signal.addEventListener('abort', abort, { once: true });
  });
}

function invalidEvent() {
  emit({ event: 'failed', kind: 'invalid' });
  unsafeOutput = true;
  controller?.abort();
}

function notify(event) {
  if (event.type === 'auth_url') {
    const url = safeUrl(event.url);
    if (!url) return invalidEvent();
    emit({ event: 'page', url });
  } else if (event.type === 'device_code') {
    const url = safeUrl(event.verificationUri);
    if (!url || typeof event.userCode !== 'string' ||
        !/^[a-zA-Z0-9 -]{1,64}$/.test(event.userCode)) return invalidEvent();
    emit({ event: 'device', url, code: event.userCode });
  } else {
    emit({ event: 'progress' });
  }
}

async function command(message) {
  if (!message || typeof message !== 'object') return emit({ event: 'failed', kind: 'invalid' });
  if (message.command === 'answer') {
    if (withdrawn.has(message.id)) return;
    if (pending && message.id === pending.id && typeof message.value === 'string' &&
        message.value.length <= 8192 && !message.value.startsWith('!')) {
      const answer = pending;
      pending = undefined;
      if (['secret', 'manual_code'].includes(answer.type) && [...message.value].length >= 8) {
        try {
          remember(message.value);
        } catch {
          answer.reject(Error());
          return;
        }
      }
      if (answers.length > 64) {
        answer.reject(Error());
      } else {
        answer.resolve(message.value);
      }
    } else emit({ event: 'failed', kind: 'invalid' });
    return;
  }
  if (message.command === 'cancel') {
    if (!busy) return emit({ event: 'failed', kind: 'invalid' });
    controller?.abort();
    if (pending) pending.reject(Error());
    pending = undefined;
    emit({ event: 'failed', kind: 'cancelled' });
    unsafeOutput = true;
    writeOutput('', () => process.exit(0));
    return;
  }
  if (busy) return emit({ event: 'failed', kind: 'busy' });
  busy = true;
  if (message.command === 'login') controller = new AbortController();
  try {
    const models = await getRuntime();
    if (controller?.signal.aborted) throw Error();
    if (message.command === 'list') {
      const credentials = await models.listCredentials();
      const connected = new Set(credentials.map(item => item.providerId));
      const providers = models.getProviders().filter(provider => provider.auth?.oauth ||
        provider.auth?.apiKey?.login).map(provider => ({
        id: provider.id,
        name: provider.name,
        oauth: !!provider.auth?.oauth,
        api_key: !!provider.auth?.apiKey?.login,
        connected: connected.has(provider.id),
      }));
      emit({ event: 'list', providers });
    } else if (message.command === 'login' && typeof message.provider === 'string' &&
        ['oauth', 'api_key'].includes(message.method)) {
      await models.login(message.provider, message.method, {
        signal: controller.signal,
        prompt: ask,
        notify,
      }, { getDeviceId: () => randomUUID() });
      emit({ event: 'done', restart_required: true });
    } else if (message.command === 'logout' && typeof message.provider === 'string') {
      await models.logout(message.provider);
      emit({ event: 'done', restart_required: true });
    } else {
      emit({ event: 'failed', kind: 'invalid' });
    }
  } catch (error) {
    const kind = error?.message === 'unsupported' ? 'unsupported' :
      controller?.signal.aborted ? 'cancelled' :
      message.command === 'logout' ? 'logout' : message.command === 'list' ? 'list' : 'login';
    emit({ event: 'failed', kind });
  } finally {
    controller = undefined;
    answers = [];
    withdrawn = new Set();
    busy = false;
  }
}

process.stdin.on('data', chunk => {
  input = Buffer.concat([input, chunk]);
  for (;;) {
    const newline = input.indexOf(10);
    if (newline < 0) break;
    const line = input.subarray(0, newline);
    input = input.subarray(newline + 1);
    if (line.length > MAX_LINE) {
      emit({ event: 'failed', kind: 'oversized' });
      process.exit(1);
    }
    try {
      void command(JSON.parse(line.toString('utf8')));
    } catch {
      emit({ event: 'failed', kind: 'invalid' });
    } finally {
      line.fill(0);
    }
  }
  if (input.length > MAX_LINE) {
    emit({ event: 'failed', kind: 'oversized' });
    process.exit(1);
  }
});
process.stdin.on('end', () => process.exit(0));
