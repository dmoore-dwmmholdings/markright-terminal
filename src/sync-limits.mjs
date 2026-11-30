// MRK-31 (MRK-R19.AC3): client-side cost, size and rate limits for sync.
// Server rules mirror the size limits (service/firebase/*.rules); the client limits keep a
// well-behaved device far below server quotas so abuse controls only trip on misuse.
export const MiB = 1024 * 1024;
export const LIMITS = Object.freeze({
  maxEnvelopeBytes: 32 * MiB,      // hard cap, equal to storage.rules
  maxIdLength: 128,                // equal to validId() in both rules files
  maxKeyEnvelopeChars: 2048,       // equal to firestore.rules keyEnvelopes
  maxParents: 16,
  uploadsPerMinute: 30,
  metadataWritesPerMinute: 120,
  maxAttempts: 8,
  backoffBaseMs: 500,
  backoffMaxMs: 5 * 60 * 1000,
  resumableChunkBytes: 8 * MiB,    // multiple of 256 KiB, as resumable uploads require
});

/** Checks an envelope against the hard cap and the tenant quota record the server keeps. */
export function checkUpload(size, quota) {
  if (!Number.isSafeInteger(size) || size <= 0) return {ok: false, code: 'invalid-size'};
  if (size > LIMITS.maxEnvelopeBytes) return {ok: false, code: 'too-large'};
  if (!quota) return {ok: false, code: 'quota-unknown'};
  if (quota.suspended) return {ok: false, code: 'suspended'};
  if (size > quota.maxObjectBytes) return {ok: false, code: 'too-large'};
  if (quota.bytesUsed + size > quota.bytesLimit) return {ok: false, code: 'quota-exceeded'};
  return {ok: true};
}

/** Token bucket: `take()` returns 0 when allowed, else the milliseconds to wait. */
export class TokenBucket {
  #tokens; #last;
  constructor({perMinute, burst = perMinute, now = () => Date.now()}) {
    if (!(perMinute > 0) || !(burst >= 1)) throw new RangeError('invalid rate');
    this.rate = perMinute / 60000; this.burst = burst; this.now = now; this.#tokens = burst; this.#last = now();
  }
  take() {
    const t = this.now();
    this.#tokens = Math.min(this.burst, this.#tokens + (t - this.#last) * this.rate); this.#last = t;
    if (this.#tokens >= 1) { this.#tokens -= 1; return 0; }
    return Math.ceil((1 - this.#tokens) / this.rate);
  }
}

/** Bounded exponential backoff with full jitter; `null` after the last attempt. */
export function backoffDelay(attempt, random = Math.random) {
  if (!Number.isInteger(attempt) || attempt < 1) throw new RangeError('attempt starts at 1');
  if (attempt >= LIMITS.maxAttempts) return null;
  const cap = Math.min(LIMITS.backoffMaxMs, LIMITS.backoffBaseMs * 2 ** (attempt - 1));
  return Math.floor(random() * cap);
}

/** Byte ranges still to send for a resumable upload after `offset` confirmed bytes. */
export function chunkPlan(total, offset = 0, chunk = LIMITS.resumableChunkBytes) {
  if (!Number.isSafeInteger(total) || total <= 0 || offset < 0 || offset > total) throw new RangeError('bad range');
  const out = [];
  for (let start = offset; start < total; start += chunk) out.push([start, Math.min(total, start + chunk)]);
  return out;
}
