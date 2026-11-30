// MRK-31 (MRK-R19.AC3): limits, content-free logs and resumable upload recovery.
import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {LIMITS, MiB, checkUpload, TokenBucket, backoffDelay, chunkPlan} from '../src/sync-limits.mjs';
import {createSyncLogger} from '../src/sync-log.mjs';
import {createOperation, advance, resumePlan, assertSameBytes, releasable} from '../src/sync-upload.mjs';

const rules = name => fs.readFileSync(new URL(`../service/firebase/${name}`, import.meta.url), 'utf8');
const D = 'a'.repeat(64);

test('client limits match the server rules', () => {
  const storage = rules('storage.rules'), firestore = rules('firestore.rules');
  assert.match(storage, new RegExp(`size <= ${LIMITS.maxEnvelopeBytes}\\b`));
  for (const text of [storage, firestore]) assert.match(text, new RegExp(`\\{1,${LIMITS.maxIdLength}\\}`));
  assert.match(firestore, new RegExp(`envelope.size\\(\\) <= ${LIMITS.maxKeyEnvelopeChars}\\b`));
  assert.equal(LIMITS.resumableChunkBytes % (256 * 1024), 0);
});

test('upload size and quota checks', () => {
  const q = {suspended: false, bytesLimit: 10 * MiB, bytesUsed: 9 * MiB, maxObjectBytes: 4 * MiB};
  assert.deepEqual(checkUpload(MiB, q), {ok: true});
  assert.equal(checkUpload(MiB + 1, q).code, 'quota-exceeded');
  assert.equal(checkUpload(5 * MiB, {...q, bytesUsed: 0}).code, 'too-large');
  assert.equal(checkUpload(LIMITS.maxEnvelopeBytes + 1, {...q, maxObjectBytes: Infinity, bytesLimit: Infinity}).code, 'too-large');
  assert.equal(checkUpload(10, {...q, suspended: true}).code, 'suspended');
  assert.equal(checkUpload(0, q).code, 'invalid-size');
  assert.equal(checkUpload(10, null).code, 'quota-unknown');
});

test('token bucket enforces the per-minute rate after a burst', () => {
  let t = 0;
  const b = new TokenBucket({perMinute: 30, burst: 3, now: () => t});
  assert.deepEqual([b.take(), b.take(), b.take()], [0, 0, 0]);
  assert.equal(b.take(), 2000);
  t += 2000; assert.equal(b.take(), 0);
  t += 600000; for (let i = 0; i < 3; i++) assert.equal(b.take(), 0);
  assert.ok(b.take() > 0);
});

test('backoff is bounded and stops after the last attempt', () => {
  assert.equal(backoffDelay(1, () => 0.999), 499);
  assert.ok(backoffDelay(LIMITS.maxAttempts - 1, () => 0.999) <= LIMITS.backoffMaxMs);
  assert.equal(backoffDelay(LIMITS.maxAttempts), null);
  assert.throws(() => backoffDelay(0), RangeError);
});

test('chunk plans resume from the confirmed offset', () => {
  assert.deepEqual(chunkPlan(10, 0, 4), [[0, 4], [4, 8], [8, 10]]);
  assert.deepEqual(chunkPlan(10, 8, 4), [[8, 10]]);
  assert.deepEqual(chunkPlan(10, 10, 4), []);
  assert.throws(() => chunkPlan(10, 11, 4), RangeError);
});

test('logs never contain document contents, keys or error messages', () => {
  const lines = [];
  const log = createSyncLogger(l => lines.push(l), () => 'T');
  const secret = '# Private diary\nmy bank PIN is 1234';
  const err = Object.assign(new Error(`failed to upload ${secret}`), {code: 'permission-denied'});
  log('upload', {op: 'op-1', phase: 'uploading', code: err, bytes: 1000, attempt: 2, content: secret, path: '/Users/x/diary.md', key: 'AAAA'});
  log('upload', {op: secret, phase: secret, code: secret});
  log('debug-dump', {content: secret});
  const out = lines.join('\n');
  assert.equal(lines.length, 2);
  for (const s of ['diary', 'PIN', '1234', '/Users', 'AAAA', 'failed to upload']) assert.equal(out.includes(s), false, s);
  assert.deepEqual(JSON.parse(lines[0]), {t: 'T', event: 'upload', op: 'op-1', phase: 'uploading', code: 'permission-denied', bytes: 1024, attempt: 2, dropped: 3});
  assert.deepEqual(JSON.parse(lines[1]), {t: 'T', event: 'upload', code: 'unknown', dropped: 2});
});

test('upload outbox walks the recoverable phases to acknowledgment', () => {
  let o = createOperation({op: 'op1', digest: D, size: 10});
  assert.equal(resumePlan(o).action, 'start-upload');
  o = advance(o, {type: 'upload-started', session: 's1'});
  o = advance(o, {type: 'upload-progress', offset: 4});
  assert.deepEqual(resumePlan(o), {action: 'resume-upload', session: 's1', ranges: [[4, 10]]});
  assert.throws(() => advance(o, {type: 'upload-complete'}), /incomplete/);
  o = advance(o, {type: 'upload-progress', offset: 10});
  o = advance(o, {type: 'upload-complete'});
  assert.equal(resumePlan(o).action, 'await-finalizer');
  o = advance(o, {type: 'finalized', digest: D, size: 10});
  o = advance(o, {type: 'revision-created'});
  assert.equal(resumePlan(o).action, 'publish-head');
  o = advance(o, {type: 'head-cas-sent'});
  assert.equal(resumePlan(o).action, 'publish-head');
  o = advance(o, {type: 'head-already-published'});
  assert.equal(o.phase, 'acknowledged');
  assert.ok(releasable(o));
  assert.throws(() => advance(o, {type: 'resume'}), /acknowledged/);
});

test('lost sessions restart the same bytes; changed bytes or digests are refused', () => {
  let o = advance(createOperation({op: 'op1', digest: D, size: 10}), {type: 'upload-started', session: 's1'});
  o = advance(advance(o, {type: 'upload-progress', offset: 6}), {type: 'session-lost'});
  assert.deepEqual(resumePlan(o), {action: 'restart-upload', ranges: chunkPlan(10, 0)});
  assert.throws(() => advance(o, {type: 'upload-progress', offset: 11}), RangeError);
  assert.throws(() => assertSameBytes(o, 'b'.repeat(64), 10), /digest-mismatch/);
  assertSameBytes(o, D, 10);
  o = advance(advance(o, {type: 'upload-progress', offset: 10}), {type: 'upload-complete'});
  assert.equal(advance(o, {type: 'finalized', digest: 'b'.repeat(64), size: 10}).phase, 'quarantine');
  assert.equal(advance(o, {type: 'finalize-rejected'}).phase, 'quarantine');
});

test('revoked auth blocks without losing the phase; repeated failures pause for the user', () => {
  let o = advance(createOperation({op: 'op1', digest: D, size: 10}), {type: 'upload-started'});
  o = advance(o, {type: 'auth-revoked'});
  assert.equal(resumePlan(o).action, 'wait-for-auth');
  o = advance(o, {type: 'resume'});
  assert.equal(o.phase, 'uploading');
  for (let i = 1; i < LIMITS.maxAttempts; i++) o = advance(o, {type: 'retryable-error'});
  assert.equal(o.phase, 'uploading');
  o = advance(o, {type: 'retryable-error'});
  assert.equal(o.phase, 'paused');
  assert.equal(resumePlan(o).action, 'wait-for-user');
  assert.equal(advance(o, {type: 'resume'}).phase, 'uploading');
});

test('a head conflict keeps the candidate as a conflict, never acknowledged', () => {
  let o = createOperation({op: 'op1', digest: D, size: 1});
  for (const e of [{type: 'upload-started'}, {type: 'upload-progress', offset: 1}, {type: 'upload-complete'}, {type: 'finalized', digest: D, size: 1},
    {type: 'revision-created'}, {type: 'head-cas-sent'}, {type: 'head-conflict'}]) o = advance(o, e);
  assert.equal(o.phase, 'conflict');
  assert.throws(() => createOperation({op: '../x', digest: D, size: 1}), TypeError);
  assert.throws(() => createOperation({op: 'x', digest: D, size: LIMITS.maxEnvelopeBytes + 1}), RangeError);
});
