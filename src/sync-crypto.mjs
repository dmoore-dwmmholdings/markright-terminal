// MRK-31 (MRK-R19.AC2): envelope v1 for client-side encrypted sync blobs.
// Uses only the platform Web Crypto implementation (AES-256-GCM, HKDF-SHA-256).
// No primitive is implemented here; this module only fixes the byte encodings.
// Candidate for security review: not approved for beta until that review passes.

const subtle = globalThis.crypto.subtle;
const te = new TextEncoder();

export const ENVELOPE_MAGIC = 'MRKE';
export const WRAP_MAGIC = 'MRKW';
export const ENVELOPE_VERSION = 1;
export const SUITE_ID = 1;
export const SUITE_NAME = 'MRK1-AES256GCM-HKDFSHA256';
export const KEY_BYTES = 32, SALT_BYTES = 32, NONCE_BYTES = 12, TAG_BYTES = 16;
export const ROLES = Object.freeze(['content', 'asset', 'manifest']);
const ID = /^[A-Za-z0-9_-]{1,128}$/;
const PROFILE = /^[A-Za-z0-9._-]{1,64}$/;

export class EnvelopeError extends Error {
  constructor(code) { super(code); this.name = 'EnvelopeError'; this.code = code; }
}
const fail = code => { throw new EnvelopeError(code); };

function u32(n) { const b = new Uint8Array(4); new DataView(b.buffer).setUint32(0, n); return b; }
function concat(parts) {
  const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
  let o = 0; for (const p of parts) { out.set(p, o); o += p.length; }
  return out;
}
const lp = bytes => concat([u32(bytes.length), bytes]);
const lps = s => lp(te.encode(s));
export const toHex = b => Array.from(b, x => x.toString(16).padStart(2, '0')).join('');
export const fromHex = h => Uint8Array.from(h.match(/../g) ?? [], x => parseInt(x, 16));

/** Canonical, versioned, length-prefixed associated data (ADR 0004). */
export function encodeContext(ctx) {
  const {tenant, collection, document, revision, role, parents, profile, epoch} = ctx ?? {};
  for (const v of [tenant, collection, document, revision, epoch]) if (typeof v !== 'string' || !ID.test(v)) fail('bad-context');
  if (!ROLES.includes(role)) fail('bad-context');
  if (typeof profile !== 'string' || !PROFILE.test(profile)) fail('bad-context');
  if (!Array.isArray(parents) || parents.length > 16 || parents.some(p => typeof p !== 'string' || !ID.test(p))) fail('bad-context');
  return concat([te.encode('MRK-AAD'), Uint8Array.of(1), lps(tenant), lps(collection), lps(document), lps(revision), lps(role),
    u32(parents.length), ...parents.map(lps), lps(profile), lps(epoch), lps(SUITE_NAME)]);
}

function checkRandom(bytes, n) {
  if (!(bytes instanceof Uint8Array) || bytes.length !== n || bytes.every(x => x === 0)) fail('random-failure');
  return bytes;
}
const defaultRandom = n => globalThis.crypto.getRandomValues(new Uint8Array(n));

export async function hkdf(ikm, salt, info, length) {
  const base = await subtle.importKey('raw', ikm, 'HKDF', false, ['deriveBits']);
  return new Uint8Array(await subtle.deriveBits({name: 'HKDF', hash: 'SHA-256', salt, info}, base, length * 8));
}
async function aesKey(raw) { return subtle.importKey('raw', raw, 'AES-GCM', false, ['encrypt', 'decrypt']); }
const blobInfo = aad => concat([lps('markright/blob-key/v1'), aad]);

function checkEpochKey(key) { if (!(key instanceof Uint8Array) || key.length !== KEY_BYTES) fail('bad-key'); }

/** Encrypts one blob. Persist the returned bytes before upload; retries resend them unchanged. */
export async function sealEnvelope({epochKey, context, plaintext, random = defaultRandom}) {
  checkEpochKey(epochKey);
  if (!(plaintext instanceof Uint8Array)) fail('bad-plaintext');
  const aad = encodeContext(context);
  const salt = checkRandom(random(SALT_BYTES), SALT_BYTES);
  const nonce = checkRandom(random(NONCE_BYTES), NONCE_BYTES);
  const key = await aesKey(await hkdf(epochKey, salt, blobInfo(aad), KEY_BYTES));
  const ct = new Uint8Array(await subtle.encrypt({name: 'AES-GCM', iv: nonce, additionalData: aad, tagLength: 128}, key, plaintext));
  return concat([te.encode(ENVELOPE_MAGIC), Uint8Array.of(ENVELOPE_VERSION, SUITE_ID), lps(context.epoch), salt, nonce, u32(ct.length), ct]);
}

/** Strict parser: exact field allowlist, no trailing bytes. Throws EnvelopeError. */
export function parseEnvelope(bytes, magic = ENVELOPE_MAGIC) {
  if (!(bytes instanceof Uint8Array) || bytes.length < 10) fail('malformed');
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  if (new TextDecoder().decode(bytes.subarray(0, 4)) !== magic) fail('malformed');
  if (bytes[4] !== ENVELOPE_VERSION) fail('unsupported-version');
  if (bytes[5] !== SUITE_ID) fail('unsupported-suite');
  let o = 6;
  const take = n => { if (n < 0 || o + n > bytes.length) fail('malformed'); const s = bytes.subarray(o, o + n); o += n; return s; };
  const idLen = view.getUint32(o); o += 4;
  if (idLen < 1 || idLen > 128) fail('malformed');
  const epoch = new TextDecoder('utf-8', {fatal: true}).decode(take(idLen));
  if (!ID.test(epoch)) fail('malformed');
  const salt = take(SALT_BYTES), nonce = take(NONCE_BYTES);
  if (o + 4 > bytes.length) fail('malformed');
  const ctLen = view.getUint32(o); o += 4;
  if (ctLen < TAG_BYTES) fail('malformed');
  const ciphertext = take(ctLen);
  if (o !== bytes.length) fail('malformed');
  return {epoch, salt, nonce, ciphertext};
}

/** Decrypts and authenticates against the context the client expects, not the one the server claims. */
export async function openEnvelope({epochKeys, context, bytes}) {
  const env = parseEnvelope(bytes);
  if (env.epoch !== context?.epoch) fail('epoch-mismatch');
  const epochKey = epochKeys instanceof Map ? epochKeys.get(env.epoch) : epochKeys;
  if (!epochKey) fail('unknown-epoch');
  checkEpochKey(epochKey);
  const aad = encodeContext(context);
  const key = await aesKey(await hkdf(epochKey, env.salt, blobInfo(aad), KEY_BYTES));
  try {
    return new Uint8Array(await subtle.decrypt({name: 'AES-GCM', iv: env.nonce, additionalData: aad, tagLength: 128}, key, env.ciphertext));
  } catch { fail('authentication-failed'); }
}

/** Storage object identity: SHA-256 of the whole encrypted envelope (never of plaintext). */
export async function envelopeDigest(bytes) { return toHex(new Uint8Array(await subtle.digest('SHA-256', bytes))); }

function wrapInfo({tenant, collection, epoch, purpose}) {
  for (const v of [tenant, collection, epoch]) if (typeof v !== 'string' || !ID.test(v)) fail('bad-context');
  if (purpose !== 'recovery') fail('bad-context');
  return concat([lps('markright/key-wrap/v1'), lps(purpose), lps(tenant), lps(collection), lps(epoch), lps(SUITE_NAME)]);
}

/**
 * Wraps an epoch key under a high-entropy 256-bit recovery secret (never a human password).
 * The recovery UX and custody model are an owner decision (MRK-R19 rationale).
 */
export async function wrapEpochKey({secret, epochKey, context, random = defaultRandom}) {
  checkEpochKey(epochKey); checkEpochKey(secret);
  const info = wrapInfo(context);
  const salt = checkRandom(random(SALT_BYTES), SALT_BYTES), nonce = checkRandom(random(NONCE_BYTES), NONCE_BYTES);
  const key = await aesKey(await hkdf(secret, salt, info, KEY_BYTES));
  const ct = new Uint8Array(await subtle.encrypt({name: 'AES-GCM', iv: nonce, additionalData: info, tagLength: 128}, key, epochKey));
  return concat([te.encode(WRAP_MAGIC), Uint8Array.of(ENVELOPE_VERSION, SUITE_ID), lps(context.epoch), salt, nonce, u32(ct.length), ct]);
}

export async function unwrapEpochKey({secret, context, bytes}) {
  checkEpochKey(secret);
  const env = parseEnvelope(bytes, WRAP_MAGIC);
  if (env.epoch !== context?.epoch) fail('epoch-mismatch');
  const info = wrapInfo(context);
  const key = await aesKey(await hkdf(secret, env.salt, info, KEY_BYTES));
  let raw;
  try { raw = new Uint8Array(await subtle.decrypt({name: 'AES-GCM', iv: env.nonce, additionalData: info, tagLength: 128}, key, env.ciphertext)); }
  catch { fail('authentication-failed'); }
  if (raw.length !== KEY_BYTES) fail('malformed');
  return raw;
}

export function generateKey(random = defaultRandom) { return checkRandom(random(KEY_BYTES), KEY_BYTES); }

/**
 * Rollback guard: a server may replay an older valid head. Accept a new head only when it
 * descends from the last head this device observed. `parentOf` returns a revision's parent id.
 */
export function checkHeadAdvance({observed, candidate, parentOf, maxDepth = 10000}) {
  if (observed == null || candidate === observed) return 'ok';
  let cursor = candidate;
  for (let i = 0; i < maxDepth && cursor != null; i++) {
    cursor = parentOf(cursor);
    if (cursor === observed) return 'ok';
  }
  return 'rollback-or-divergence';
}
