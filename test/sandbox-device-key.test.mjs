// MRK-60 / MRK-R11.AC2: the trust-store device key persists in the macOS
// Keychain. Tests use a throwaway keychain file in the temp directory, never
// the login keychain, and delete it afterwards.
import test from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { randomBytes } from 'node:crypto';
import { MacKeychainDeviceKeyStore, MemoryDeviceKeyStore, DeviceKeyUnavailable, SECURITY_TOOL } from '../src/sandbox/device-key.mjs';
import { MemoryTrustStorage, TrustStore } from '../src/sandbox/trust.mjs';
import { UserActivation } from '../src/sandbox/activation.mjs';

const darwin = { skip: process.platform !== 'darwin' && 'the Keychain store is macOS only' };
const RUNTIME = Object.freeze({ id: 'quickjs-emscripten', version: '0.32.0' });
const script = { id: 'doc-1#calc', source: 'return 1;', dependencies: [], declaredInputs: [] };
const security = (...args) => spawnSync(SECURITY_TOOL, args, { encoding: 'utf8' });

function throwawayKeychain() {
  const dir = mkdtempSync(join(tmpdir(), 'mrk60-kc-'));
  const path = join(dir, 'trust-test.keychain-db');
  const password = randomBytes(16).toString('hex'); // test-only, discarded with the file
  assert.equal(security('create-keychain', '-p', password, path).status, 0, 'create-keychain');
  assert.equal(security('unlock-keychain', '-p', password, path).status, 0, 'unlock-keychain');
  return { path, dispose() { security('delete-keychain', path); rmSync(dir, { recursive: true, force: true }); } };
}

const storeWith = async (deviceKeyStore, storage, activation = new UserActivation()) => ({ activation, trust: await TrustStore.create({ activation, storage, deviceKeyStore }) });

test('trust survives a restart when the device key is in the Keychain', { ...darwin, timeout: 30000 }, async () => {
  const kc = throwawayKeychain();
  try {
    const storage = new MemoryTrustStorage();
    const keys = () => new MacKeychainDeviceKeyStore({ keychain: kc.path });
    const first = await storeWith(keys(), storage);
    assert.equal((await first.trust.grant(script, RUNTIME, first.activation.mint({ purpose: 'trust-script', target: script.id }))).granted, true);
    // "Restart": new key store object, new trust store, same keychain and records.
    const second = await storeWith(keys(), storage);
    assert.equal((await second.trust.check(script, RUNTIME)).trusted, true);
    // A changed script is still not trusted after the restart.
    assert.equal((await second.trust.check({ ...script, source: 'return 2;' }, RUNTIME)).reason, 'changed');
  } finally { kc.dispose(); }
});

test('the loaded key is non-extractable and the item holds a 256-bit key', { ...darwin, timeout: 30000 }, async () => {
  const kc = throwawayKeychain();
  try {
    const key = await new MacKeychainDeviceKeyStore({ keychain: kc.path }).loadOrCreate();
    assert.equal(key.extractable, false);
    assert.deepEqual([key.algorithm.name, key.algorithm.hash.name, key.algorithm.length], ['HMAC', 'SHA-256', 256]);
    await assert.rejects(() => globalThis.crypto.subtle.exportKey('raw', key));
    // The item exists once, under the expected service and account.
    const found = security('find-generic-password', '-s', 'com.dwmm.markright.trust-device-key', '-a', 'trust-store-v1', kc.path);
    assert.equal(found.status, 0);
  } finally { kc.dispose(); }
});

test('records made under another device key are not trusted (copied or synced records)', { ...darwin, timeout: 30000 }, async () => {
  const a = throwawayKeychain();
  const b = throwawayKeychain();
  try {
    const storage = new MemoryTrustStorage();
    const onA = await storeWith(new MacKeychainDeviceKeyStore({ keychain: a.path }), storage);
    await onA.trust.grant(script, RUNTIME, onA.activation.mint({ purpose: 'trust-script', target: script.id }));
    const onB = await storeWith(new MacKeychainDeviceKeyStore({ keychain: b.path }), new MemoryTrustStorage());
    const copied = new MemoryTrustStorage(); copied.write(storage.read());
    const onBWithCopy = await storeWith(new MacKeychainDeviceKeyStore({ keychain: b.path }), copied);
    assert.equal((await onB.trust.check(script, RUNTIME)).trusted, false);
    assert.equal((await onBWithCopy.trust.check(script, RUNTIME)).reason, 'never-trusted');
  } finally { a.dispose(); b.dispose(); }
});

test('a damaged or foreign Keychain item fails closed instead of minting a new key', { ...darwin, timeout: 30000 }, async () => {
  const kc = throwawayKeychain();
  try {
    assert.equal(security('add-generic-password', '-s', 'com.dwmm.markright.trust-device-key', '-a', 'trust-store-v1', '-w', 'not-a-key', kc.path).status, 0);
    await assert.rejects(() => new MacKeychainDeviceKeyStore({ keychain: kc.path }).loadOrCreate(), DeviceKeyUnavailable);
    await assert.rejects(() => TrustStore.create({ activation: new UserActivation(), deviceKeyStore: new MacKeychainDeviceKeyStore({ keychain: kc.path }) }), DeviceKeyUnavailable);
  } finally { kc.dispose(); }
});

test('an unreadable keychain fails closed', { ...darwin, timeout: 30000 }, async () => {
  const dir = mkdtempSync(join(tmpdir(), 'mrk60-kc-'));
  try {
    await assert.rejects(() => new MacKeychainDeviceKeyStore({ keychain: join(dir, 'missing.keychain-db') }).loadOrCreate(), DeviceKeyUnavailable);
  } finally { rmSync(dir, { recursive: true, force: true }); }
});

test('key store input checks, platform gate and the memory store', async () => {
  assert.throws(() => new MacKeychainDeviceKeyStore({ service: 'a" -w x' }), TypeError);
  assert.throws(() => new MacKeychainDeviceKeyStore({ keychain: 'relative.keychain' }), TypeError);
  assert.throws(() => new MacKeychainDeviceKeyStore({ keychain: '/tmp/a b' }), TypeError);
  await assert.rejects(() => new MacKeychainDeviceKeyStore({ platform: 'linux' }).loadOrCreate(), DeviceKeyUnavailable);
  const memory = new MemoryDeviceKeyStore();
  assert.equal(await memory.loadOrCreate(), await memory.loadOrCreate());
  const key = await memory.loadOrCreate();
  await assert.rejects(() => TrustStore.create({ activation: new UserActivation(), deviceKey: key, deviceKeyStore: memory }), TypeError);
});
