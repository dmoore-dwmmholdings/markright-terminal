// MRK-23 / MRK-R11.AC2: local script trust.
//
// - Untrusted by default. Trust exists only after grant() with a host-minted
//   'trust-script' activation for that script.
// - A grant is bound to a SHA-256 digest of the script source, its declared
//   inputs, every dependency digest, the runtime id/version and the host API
//   version. Any change to one of these is a different digest: not trusted.
// - Records are authenticated with an HMAC under a non-extractable per-device
//   key. A record copied, imported or synced from anywhere else fails
//   verification, so trust never travels as execution permission. There is no
//   sync export of trust at all.

import { HOST_API_VERSION, hasExactKeys } from './protocol.mjs';

export const TRUST_SCHEMA = 'markright.trust/0.1';
const DIGEST = /^sha256:[0-9a-f]{64}$/;
const ID = /^[A-Za-z0-9][A-Za-z0-9._:/#-]{0,255}$/;
const subtle = globalThis.crypto.subtle;
const encoder = new TextEncoder();
const hex = (buffer) => Array.from(new Uint8Array(buffer), (b) => b.toString(16).padStart(2, '0')).join('');

export async function sha256(text) { return `sha256:${hex(await subtle.digest('SHA-256', encoder.encode(text)))}`; }

/** Throws TypeError when the descriptor is not exactly a script descriptor. */
export function normalizeScript(script) {
  if (!hasExactKeys(script, ['id', 'source', 'dependencies', 'declaredInputs'])) throw new TypeError('Script descriptor must be exactly id, source, dependencies, declaredInputs');
  const { id, source, dependencies, declaredInputs } = script;
  if (typeof id !== 'string' || !ID.test(id)) throw new TypeError('Script id is malformed');
  if (typeof source !== 'string' || source.length > 256 * 1024) throw new TypeError('Script source is malformed');
  if (!Array.isArray(dependencies) || dependencies.length > 256) throw new TypeError('Dependencies are malformed');
  const deps = dependencies.map((d) => {
    if (!hasExactKeys(d, ['id', 'digest']) || typeof d.id !== 'string' || !ID.test(d.id) || typeof d.digest !== 'string' || !DIGEST.test(d.digest)) throw new TypeError('Dependency is malformed');
    return [d.id, d.digest];
  }).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  if (new Set(deps.map((d) => d[0])).size !== deps.length) throw new TypeError('Duplicate dependency id');
  if (!Array.isArray(declaredInputs) || declaredInputs.length > 256 || declaredInputs.some((n) => typeof n !== 'string' || !ID.test(n))) throw new TypeError('Declared inputs are malformed');
  const inputs = [...declaredInputs].sort();
  if (new Set(inputs).size !== inputs.length) throw new TypeError('Duplicate declared input');
  return { id, source, deps, inputs };
}

function normalizeRuntime(runtime) {
  if (!hasExactKeys(runtime, ['id', 'version']) || typeof runtime.id !== 'string' || typeof runtime.version !== 'string') throw new TypeError('Runtime descriptor is malformed');
  return [runtime.id, runtime.version];
}

/** Digest a trust grant is bound to. Canonical: order of deps/inputs does not matter. */
export async function scriptDigest(script, runtime) {
  const s = normalizeScript(script);
  return sha256(JSON.stringify([TRUST_SCHEMA, HOST_API_VERSION, normalizeRuntime(runtime), s.id, s.source, s.deps, s.inputs]));
}

export class MemoryTrustStorage {
  #records = [];
  read() { return this.#records.map((r) => ({ ...r })); }
  write(records) { this.#records = records.map((r) => ({ ...r })); }
}

export class TrustStore {
  #key;
  #activation;
  #storage;
  #grants = new Map(); // script id -> digest (verified)

  constructor(token, { key, activation, storage }) {
    if (token !== CONSTRUCT) throw new TypeError('Use TrustStore.create()');
    this.#key = key;
    this.#activation = activation;
    this.#storage = storage;
  }

  /** A fresh non-extractable key. For a key that survives restarts pass a DeviceKeyStore (device-key.mjs). */
  static generateDeviceKey() { return subtle.generateKey({ name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']); }

  /** Creates a store bound to a device key and loads only records that key verifies. */
  static async create({ activation, storage = new MemoryTrustStorage(), deviceKey, deviceKeyStore }) {
    if (!activation || typeof activation.consume !== 'function') throw new TypeError('TrustStore needs a UserActivation');
    if (deviceKey && deviceKeyStore) throw new TypeError('Pass deviceKey or deviceKeyStore, not both');
    // MRK-60: a DeviceKeyStore (macOS Keychain) keeps the key across restarts.
    // Its errors propagate: the caller must not silently fall back to a
    // different key, or grants made under it would look lost or forged.
    const key = deviceKey ?? (deviceKeyStore ? await deviceKeyStore.loadOrCreate() : await TrustStore.generateDeviceKey());
    if (!(key instanceof CryptoKey) || key.extractable || key.algorithm.name !== 'HMAC') throw new TypeError('Device key must be a non-extractable HMAC CryptoKey');
    const store = new TrustStore(CONSTRUCT, { key, activation, storage });
    await store.#load();
    return store;
  }

  async #mac(id, digest) { return hex(await subtle.sign('HMAC', this.#key, encoder.encode(JSON.stringify([TRUST_SCHEMA, id, digest])))); }

  async #load() {
    let records;
    try { records = this.#storage.read(); } catch { records = []; }
    if (!Array.isArray(records)) return;
    for (const r of records.slice(0, 4096)) {
      if (!hasExactKeys(r, ['schema', 'id', 'digest', 'mac']) || r.schema !== TRUST_SCHEMA || typeof r.id !== 'string' || !DIGEST.test(String(r.digest)) || !/^[0-9a-f]{64}$/.test(String(r.mac))) continue;
      let valid = false;
      try { valid = await subtle.verify('HMAC', this.#key, Uint8Array.from(r.mac.match(/../g), (h) => parseInt(h, 16)), encoder.encode(JSON.stringify([TRUST_SCHEMA, r.id, r.digest]))); } catch { valid = false; }
      if (valid) this.#grants.set(r.id, r.digest);
    }
  }

  async #persist() {
    const records = [];
    for (const [id, digest] of this.#grants) records.push({ schema: TRUST_SCHEMA, id, digest, mac: await this.#mac(id, digest) });
    this.#storage.write(records);
  }

  /** Grant trust for exactly this code. Needs a fresh 'trust-script' activation for script.id. */
  async grant(script, runtime, activationToken) {
    let digest;
    try { digest = await scriptDigest(script, runtime); } catch { return { granted: false, reason: 'invalid-script' }; }
    if (!this.#activation.consume(activationToken, { purpose: 'trust-script', target: script.id })) return { granted: false, reason: 'no-user-activation' };
    this.#grants.set(script.id, digest);
    await this.#persist();
    return { granted: true, digest };
  }

  async revoke(id) { if (this.#grants.delete(id)) await this.#persist(); }

  /** Never throws. trusted is true only for an exact digest match of a verified local grant. */
  async check(script, runtime) {
    let digest;
    try { digest = await scriptDigest(script, runtime); } catch { return { trusted: false, reason: 'invalid-script' }; }
    const granted = this.#grants.get(script.id);
    if (granted === undefined) return { trusted: false, reason: 'never-trusted', digest };
    if (granted !== digest) return { trusted: false, reason: 'changed', digest };
    return { trusted: true, reason: 'trusted', digest };
  }
}

const CONSTRUCT = Symbol('TrustStore.create');
