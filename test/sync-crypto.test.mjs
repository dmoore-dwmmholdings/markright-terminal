// MRK-31 (MRK-R19.AC2): envelope v1 vectors, primitive vectors and hostile-server cases.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import nodeCrypto from 'node:crypto';
import {
  sealEnvelope, openEnvelope, parseEnvelope, envelopeDigest, encodeContext, hkdf, wrapEpochKey, unwrapEpochKey,
  generateKey, checkHeadAdvance, toHex, fromHex, EnvelopeError,
} from '../src/sync-crypto.mjs';

const vectors = JSON.parse(fs.readFileSync(new URL('../fixtures/sync/envelope-v1-vectors.json', import.meta.url), 'utf8'));
const te = new TextEncoder();
const ctx = (over = {}) => ({tenant: 'alice', collection: 'notes', document: 'doc-1', revision: 'rev-2', role: 'content', parents: ['rev-1'], profile: 'markright-0.1', epoch: 'e1', ...over});
const code = c => err => err instanceof EnvelopeError && err.code === c;

test('HKDF-SHA-256 matches RFC 5869 test case 1', async () => {
  const okm = await hkdf(new Uint8Array(22).fill(0x0b), fromHex('000102030405060708090a0b0c'), fromHex('f0f1f2f3f4f5f6f7f8f9'), 42);
  assert.equal(toHex(okm), '3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865');
});

test('envelope vectors are reproduced exactly and by an independent node:crypto path', async () => {
  const epochKey = fromHex(vectors.epochKey), salt = fromHex(vectors.salt), nonce = fromHex(vectors.nonce);
  for (const v of vectors.envelopes) {
    const random = (() => { let i = 0; return () => (i++ === 0 ? salt : nonce); })();
    const env = await sealEnvelope({epochKey, context: v.context, plaintext: te.encode(v.plaintextUtf8), random});
    assert.equal(toHex(env), v.envelope, v.name);
    assert.equal(await envelopeDigest(env), v.sha256);
    assert.equal(toHex(encodeContext(v.context)), v.aad);
    // Independent construction with the classic node:crypto API.
    const aad = Buffer.from(v.aad, 'hex');
    const label = Buffer.from('markright/blob-key/v1');
    const info = Buffer.concat([Buffer.from([0, 0, 0, label.length]), label, aad]);
    const key = Buffer.from(nodeCrypto.hkdfSync('sha256', epochKey, salt, info, 32));
    const cipher = nodeCrypto.createCipheriv('aes-256-gcm', key, nonce).setAAD(aad);
    const ct = Buffer.concat([cipher.update(Buffer.from(v.plaintextUtf8)), cipher.final(), cipher.getAuthTag()]);
    assert.ok(Buffer.from(v.envelope, 'hex').subarray(-ct.length).equals(ct), `${v.name} ciphertext`);
    assert.equal(new TextDecoder().decode(await openEnvelope({epochKeys: epochKey, context: v.context, bytes: env})), v.plaintextUtf8);
  }
});

test('recovery wrap vector unwraps to the epoch key', async () => {
  const w = vectors.wraps[0];
  const raw = await unwrapEpochKey({secret: fromHex(w.secret), context: w.context, bytes: fromHex(w.wrapped)});
  assert.equal(toHex(raw), vectors.epochKey);
  await assert.rejects(unwrapEpochKey({secret: generateKey(), context: w.context, bytes: fromHex(w.wrapped)}), code('authentication-failed'));
  await assert.rejects(unwrapEpochKey({secret: fromHex(w.secret), context: {...w.context, collection: 'other'}, bytes: fromHex(w.wrapped)}), code('authentication-failed'));
});

test('fresh salt and nonce make equal plaintexts unlinkable', async () => {
  const k = generateKey(), p = te.encode('same text');
  const a = await sealEnvelope({epochKey: k, context: ctx(), plaintext: p});
  const b = await sealEnvelope({epochKey: k, context: ctx(), plaintext: p});
  assert.notEqual(await envelopeDigest(a), await envelopeDigest(b));
  assert.equal(toHex(a).includes(toHex(p)), false);
});

test('a hostile server cannot swap context: tenant, document, revision, parents, role, epoch', async () => {
  const k = generateKey();
  const env = await sealEnvelope({epochKey: k, context: ctx(), plaintext: te.encode('secret')});
  for (const over of [{tenant: 'bob'}, {collection: 'c2'}, {document: 'doc-2'}, {revision: 'rev-9'}, {parents: []}, {parents: ['rev-0']},
    {role: 'asset'}, {profile: 'markright-0.2'}]) {
    await assert.rejects(openEnvelope({epochKeys: k, context: ctx(over), bytes: env}), code('authentication-failed'), JSON.stringify(over));
  }
  await assert.rejects(openEnvelope({epochKeys: k, context: ctx({epoch: 'e2'}), bytes: env}), code('epoch-mismatch'));
  await assert.rejects(openEnvelope({epochKeys: new Map([['e9', k]]), context: ctx(), bytes: env}), code('unknown-epoch'));
  await assert.rejects(openEnvelope({epochKeys: generateKey(), context: ctx(), bytes: env}), code('authentication-failed'));
});

test('malformed, truncated, extended and downgraded envelopes fail closed', async () => {
  const k = generateKey();
  const env = await sealEnvelope({epochKey: k, context: ctx(), plaintext: te.encode('secret text')});
  const flip = i => { const c = env.slice(); c[i] ^= 1; return c; };
  await assert.rejects(openEnvelope({epochKeys: k, context: ctx(), bytes: flip(env.length - 1)}), code('authentication-failed'));
  await assert.rejects(openEnvelope({epochKeys: k, context: ctx(), bytes: flip(20)}), code('authentication-failed'));
  assert.throws(() => parseEnvelope(flip(0)), code('malformed'));
  assert.throws(() => parseEnvelope(flip(4)), code('unsupported-version'));
  assert.throws(() => parseEnvelope(flip(5)), code('unsupported-suite'));
  for (const n of [0, 5, 9, 20, 60, env.length - 1]) assert.throws(() => parseEnvelope(env.slice(0, n)), code('malformed'));
  assert.throws(() => parseEnvelope(new Uint8Array([...env, 0])), code('malformed'));
  const huge = env.slice(); new DataView(huge.buffer).setUint32(6, 0xffffffff);
  assert.throws(() => parseEnvelope(huge), code('malformed'));
  assert.throws(() => parseEnvelope('not bytes'), code('malformed'));
});

test('context encoding rejects ambiguous or path-like identifiers', () => {
  for (const over of [{tenant: ''}, {document: '../x'}, {revision: 'a/b'}, {role: 'script'}, {parents: 'rev-1'}, {parents: Array(17).fill('p')},
    {profile: 'x'.repeat(65)}, {epoch: 'é'}]) {
    assert.throws(() => encodeContext(ctx(over)), code('bad-context'), JSON.stringify(over));
  }
  // Length prefixes keep concatenation unambiguous.
  assert.notEqual(toHex(encodeContext(ctx({parents: ['ab', 'c']}))), toHex(encodeContext(ctx({parents: ['a', 'bc']}))));
});

test('randomness failure and bad keys fail closed', async () => {
  await assert.rejects(sealEnvelope({epochKey: generateKey(), context: ctx(), plaintext: te.encode('x'), random: n => new Uint8Array(n)}), code('random-failure'));
  await assert.rejects(sealEnvelope({epochKey: generateKey(), context: ctx(), plaintext: te.encode('x'), random: () => new Uint8Array(4)}), code('random-failure'));
  await assert.rejects(sealEnvelope({epochKey: new Uint8Array(16), context: ctx(), plaintext: te.encode('x')}), code('bad-key'));
  await assert.rejects(wrapEpochKey({secret: generateKey(), epochKey: generateKey(), context: {tenant: 'a', collection: 'c', epoch: 'e', purpose: 'escrow'}}), code('bad-context'));
});

test('replayed older heads are reported as rollback, descendants are accepted', () => {
  const parents = {r3: 'r2', r2: 'r1', r1: null, x1: 'r1'};
  const parentOf = id => parents[id] ?? null;
  assert.equal(checkHeadAdvance({observed: null, candidate: 'r1', parentOf}), 'ok');
  assert.equal(checkHeadAdvance({observed: 'r1', candidate: 'r3', parentOf}), 'ok');
  assert.equal(checkHeadAdvance({observed: 'r2', candidate: 'r2', parentOf}), 'ok');
  assert.equal(checkHeadAdvance({observed: 'r3', candidate: 'r1', parentOf}), 'rollback-or-divergence');
  assert.equal(checkHeadAdvance({observed: 'r2', candidate: 'x1', parentOf}), 'rollback-or-divergence');
});
