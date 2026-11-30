// MRK-31 (MRK-R19.AC3): recoverable, resumable upload outbox for one encrypted envelope.
// States follow ADR 0004: local -> uploading -> staged -> verified -> revision-created
// -> head-cas -> acknowledged, with conflict, quarantine, blocked and paused branches.
// Pure state machine: the caller persists every returned record before acting on it.
import {LIMITS, backoffDelay, chunkPlan} from './sync-limits.mjs';

const ID = /^[A-Za-z0-9_-]{1,128}$/, DIGEST = /^[0-9a-f]{64}$/;
const ACTIVE = ['local', 'uploading', 'staged', 'verified', 'revision-created', 'head-cas'];
const TERMINAL = ['acknowledged', 'conflict', 'quarantine'];

export function createOperation({op, digest, size}) {
  if (!ID.test(op ?? '') || !DIGEST.test(digest ?? '')) throw new TypeError('invalid operation identity');
  if (!Number.isSafeInteger(size) || size <= 0 || size > LIMITS.maxEnvelopeBytes) throw new RangeError('invalid size');
  return Object.freeze({op, digest, size, phase: 'local', offset: 0, session: null, attempt: 0, resumeTo: null});
}

const set = (o, patch) => Object.freeze({...o, ...patch});

/** Applies one event; throws on an event that is not valid in the current phase. */
export function advance(o, event) {
  const {type} = event;
  if (TERMINAL.includes(o.phase)) throw new Error(`operation is ${o.phase}`);
  if (type === 'auth-revoked') return set(o, {phase: 'blocked', resumeTo: ACTIVE.includes(o.phase) ? o.phase : o.resumeTo});
  if (type === 'resume') {
    if (o.phase !== 'blocked' && o.phase !== 'paused') throw new Error('nothing to resume');
    return set(o, {phase: o.resumeTo, resumeTo: null, attempt: 0});
  }
  if (type === 'retryable-error') {
    if (!ACTIVE.includes(o.phase)) throw new Error('not active');
    const attempt = o.attempt + 1;
    if (backoffDelay(attempt, () => 0) === null) return set(o, {phase: 'paused', resumeTo: o.phase, attempt});
    return set(o, {attempt});
  }
  const expect = (phase) => { if (o.phase !== phase) throw new Error(`${type} not valid in ${o.phase}`); };
  switch (type) {
    case 'upload-started': expect('local'); return set(o, {phase: 'uploading', session: event.session ?? null, offset: 0});
    case 'upload-progress': {
      expect('uploading');
      if (!Number.isSafeInteger(event.offset) || event.offset < o.offset || event.offset > o.size) throw new RangeError('bad offset');
      return set(o, {offset: event.offset});
    }
    case 'session-lost': expect('uploading'); return set(o, {session: null, offset: 0});
    case 'upload-complete': expect('uploading'); if (o.offset !== o.size) throw new Error('upload incomplete'); return set(o, {phase: 'staged', attempt: 0});
    case 'finalized':
      expect('staged');
      if (event.digest !== o.digest || event.size !== o.size) return set(o, {phase: 'quarantine'});
      return set(o, {phase: 'verified', attempt: 0});
    case 'finalize-rejected': expect('staged'); return set(o, {phase: 'quarantine'});
    case 'revision-created': expect('verified'); return set(o, {phase: 'revision-created', attempt: 0});
    case 'head-cas-sent': expect('revision-created'); return set(o, {phase: 'head-cas'});
    case 'head-published': case 'head-already-published': expect('head-cas'); return set(o, {phase: 'acknowledged'});
    case 'head-conflict': expect('head-cas'); return set(o, {phase: 'conflict'});
    default: throw new Error(`unknown event ${type}`);
  }
}

/** What to do after a crash or restart, from the persisted record alone. */
export function resumePlan(o) {
  switch (o.phase) {
    case 'local': return {action: 'start-upload'};
    case 'uploading': return o.session
      ? {action: 'resume-upload', session: o.session, ranges: chunkPlan(o.size, o.offset)}
      : {action: 'restart-upload', ranges: chunkPlan(o.size, 0)};
    case 'staged': return {action: 'await-finalizer'};
    case 'verified': return {action: 'create-revision'};
    case 'revision-created': case 'head-cas': return {action: 'publish-head'};
    case 'blocked': return {action: 'wait-for-auth'};
    case 'paused': return {action: 'wait-for-user'};
    default: return {action: 'none'};
  }
}

/** Retries must resend the persisted ciphertext, never re-encrypt. */
export function assertSameBytes(o, digest, size) {
  if (digest !== o.digest || size !== o.size) throw new Error('digest-mismatch: persisted envelope changed');
}

/** Only an acknowledged or conflicted operation may release its outbox slot; local source is never deleted here. */
export const releasable = o => o.phase === 'acknowledged' || o.phase === 'conflict';
