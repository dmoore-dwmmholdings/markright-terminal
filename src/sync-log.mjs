// MRK-31 (MRK-R19.AC3): sync diagnostics that never contain document contents.
// Allowlist only: unknown events and fields are dropped, strings must look like ids,
// error messages are never copied (they can quote content), sizes are bucketed.
const ID = /^[A-Za-z0-9_-]{1,128}$/;
export const EVENTS = Object.freeze(['upload', 'finalize', 'revision', 'head', 'download', 'enroll', 'auth', 'quota', 'retry']);
export const PHASES = Object.freeze(['local', 'uploading', 'staged', 'verified', 'revision-created', 'head-cas', 'acknowledged',
  'conflict', 'quarantine', 'blocked', 'paused']);
export const CODES = Object.freeze(['ok', 'permission-denied', 'unauthenticated', 'quota-exceeded', 'suspended', 'too-large',
  'invalid-size', 'conflict', 'unavailable', 'deadline-exceeded', 'authentication-failed', 'malformed', 'rollback-or-divergence',
  'digest-mismatch', 'unknown']);

const bucket = n => (n <= 0 ? 0 : 2 ** Math.ceil(Math.log2(n)));
const FIELDS = {
  op: v => (typeof v === 'string' && ID.test(v) ? v : undefined),
  phase: v => (PHASES.includes(v) ? v : undefined),
  code: v => (CODES.includes(v) ? v : 'unknown'),
  attempt: v => (Number.isInteger(v) && v >= 0 && v < 1000 ? v : undefined),
  durationMs: v => (Number.isFinite(v) && v >= 0 ? Math.round(v) : undefined),
  bytes: v => (Number.isSafeInteger(v) && v >= 0 ? bucket(v) : undefined),
};

export function createSyncLogger(sink, now = () => new Date().toISOString()) {
  return function log(event, fields = {}) {
    if (!EVENTS.includes(event)) return null;
    const entry = {t: now(), event};
    let dropped = 0;
    for (const [k, v] of Object.entries(fields ?? {})) {
      const clean = Object.hasOwn(FIELDS, k) ? FIELDS[k](k === 'code' && v instanceof Error ? v.code : v) : undefined;
      if (clean === undefined) dropped++; else entry[k] = clean;
    }
    if (dropped) entry.dropped = dropped;
    sink(JSON.stringify(entry));
    return entry;
  };
}
