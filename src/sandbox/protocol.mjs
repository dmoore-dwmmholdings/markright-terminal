// MRK-23 / MRK-R11: sandbox wire protocol, quotas and bounded plain-data checks.
// Everything that crosses the host <-> worker boundary is validated here.
// Nothing in this file executes guest code.

export const SANDBOX_PROTOCOL = 1;
export const HOST_API_VERSION = '0.1';

// Defaults are deliberately small. A caller may lower any limit, and may
// raise one only up to HARD_MAXIMUMS; it can never remove a limit.
export const DEFAULT_LIMITS = Object.freeze({
  cpuMs: 100,            // cooperative QuickJS interrupt deadline (NOT a hard cap)
  interruptPolls: 1_000_000, // cooperative interrupt poll budget
  wallMs: 1_000,         // hard cap: worker terminated after this, measured from dispatch
  startupMs: 10_000,     // hard cap on worker + runtime start before dispatch
  memoryBytes: 8 * 1024 * 1024,
  stackBytes: 256 * 1024,
  outputBytes: 64 * 1024,
  sourceBytes: 64 * 1024,
  inputBytes: 64 * 1024,
});

export const HARD_MAXIMUMS = Object.freeze({
  cpuMs: 2_000,
  interruptPolls: 50_000_000,
  wallMs: 5_000,
  startupMs: 30_000,
  memoryBytes: 32 * 1024 * 1024,
  stackBytes: 1024 * 1024,
  outputBytes: 256 * 1024,
  sourceBytes: 256 * 1024,
  inputBytes: 256 * 1024,
});

// Worker-thread V8 limits (defence in depth for the worker's own JS; QuickJS
// linear memory is capped separately by the QuickJS allocator limit).
export const WORKER_RESOURCE_LIMITS = Object.freeze({
  maxOldGenerationSizeMb: 48,
  maxYoungGenerationSizeMb: 8,
  codeRangeSizeMb: 16,
  stackSizeMb: 2,
});

export const ERROR_MESSAGE_MAX = 512;
const FORBIDDEN_KEYS = new Set(['__proto__', 'constructor', 'prototype']);

export class SandboxInputError extends Error {
  constructor(code, message) { super(message); this.name = 'SandboxInputError'; this.code = code; }
}
const reject = (code, message) => { throw new SandboxInputError(code, message); };

export const utf8Length = (s) => Buffer.byteLength(s, 'utf8');
const isPlainObject = (v) => v !== null && typeof v === 'object' && Object.getPrototypeOf(v) === Object.prototype;

/** Exact own-key check: no missing required keys, no unknown keys. */
export function hasExactKeys(value, required, optional = []) {
  if (!isPlainObject(value)) return false;
  const keys = Reflect.ownKeys(value);
  if (keys.some((k) => typeof k !== 'string' || (!required.includes(k) && !optional.includes(k)))) return false;
  return required.every((k) => Object.hasOwn(value, k));
}

export function resolveLimits(requested) {
  if (requested === undefined) return { ...DEFAULT_LIMITS };
  const names = Object.keys(DEFAULT_LIMITS);
  if (!hasExactKeys(requested, [], names)) reject('bad-limits', 'Unknown or malformed limit');
  const limits = { ...DEFAULT_LIMITS };
  for (const name of names) {
    if (!Object.hasOwn(requested, name)) continue;
    const descriptor = Object.getOwnPropertyDescriptor(requested, name);
    const value = descriptor.value;
    if (!('value' in descriptor) || !Number.isSafeInteger(value) || value < 1) reject('bad-limits', `Limit ${name} must be a positive integer`);
    if (value > HARD_MAXIMUMS[name]) reject('bad-limits', `Limit ${name} exceeds the host maximum`);
    limits[name] = value;
  }
  return limits;
}

/**
 * Serialize caller-supplied inputs as bounded JSON. Only plain data is
 * accepted: plain objects, arrays, strings, finite numbers, booleans, null.
 * Getters, proxies' traps on non-plain objects, functions, symbols, BigInt,
 * cycles, sparse arrays and prototype keys are refused, never coerced.
 */
export function encodePlainData(value, { maxBytes, maxDepth = 12, maxNodes = 4096, maxString = 16384 } = {}) {
  let nodes = 0;
  const seen = new Set();
  const walk = (v, depth) => {
    if (++nodes > maxNodes) reject('bad-input', 'Input has too many values');
    if (depth > maxDepth) reject('bad-input', 'Input nesting too deep');
    if (v === null || typeof v === 'boolean') return v;
    if (typeof v === 'string') { if (v.length > maxString) reject('bad-input', 'Input string too long'); return v; }
    if (typeof v === 'number') { if (!Number.isFinite(v)) reject('bad-input', 'Input number not finite'); return v; }
    if (typeof v !== 'object') reject('bad-input', `Input type ${typeof v} is not plain data`);
    if (seen.has(v)) reject('bad-input', 'Input is cyclic or shared');
    seen.add(v);
    if (Array.isArray(v)) {
      if (Object.getPrototypeOf(v) !== Array.prototype) reject('bad-input', 'Input array has a foreign prototype');
      const out = [];
      for (let i = 0; i < v.length; i++) {
        const d = Object.getOwnPropertyDescriptor(v, i);
        if (!d || !('value' in d)) reject('bad-input', 'Input array is sparse or has accessors');
        out.push(walk(d.value, depth + 1));
      }
      if (Reflect.ownKeys(v).length !== v.length + 1) reject('bad-input', 'Input array has extra properties');
      return out;
    }
    if (!isPlainObject(v)) reject('bad-input', 'Input object is not a plain object');
    const out = {};
    for (const key of Reflect.ownKeys(v)) {
      if (typeof key !== 'string') reject('bad-input', 'Input has a symbol key');
      if (FORBIDDEN_KEYS.has(key)) reject('bad-input', `Input key ${key} is not allowed`);
      const d = Object.getOwnPropertyDescriptor(v, key);
      if (!('value' in d)) reject('bad-input', 'Input object has an accessor');
      if (++nodes > maxNodes) reject('bad-input', 'Input has too many values');
      out[key] = walk(d.value, depth + 1);
    }
    return out;
  };
  const json = JSON.stringify(walk(value, 0));
  if (maxBytes !== undefined && utf8Length(json) > maxBytes) reject('bad-input', 'Input exceeds its byte quota');
  return json;
}

/** Validate a document-side execution request before any worker starts. */
export function validateExecutionRequest(request) {
  if (!hasExactKeys(request, ['source'], ['inputs', 'limits'])) reject('bad-request', 'Execution request must have exactly source, inputs?, limits?');
  const limits = resolveLimits(request.limits);
  const { source } = request;
  if (typeof source !== 'string') reject('bad-request', 'Source must be a string');
  if (utf8Length(source) > limits.sourceBytes) reject('bad-request', 'Source exceeds its byte quota');
  if (source.includes('\u0000')) reject('bad-request', 'Source contains NUL');
  const inputJSON = encodePlainData(request.inputs === undefined ? {} : request.inputs, { maxBytes: limits.inputBytes });
  return Object.freeze({ source, inputJSON, limits: Object.freeze(limits) });
}

// ---- Host -> worker frame -------------------------------------------------

export function makeExecuteFrame(validated) {
  return { type: 'execute', protocol: SANDBOX_PROTOCOL, source: validated.source, inputJSON: validated.inputJSON, limits: { ...validated.limits } };
}

/** Worker-side check of the frame it receives; never trusts the sender. */
export function parseExecuteFrame(frame) {
  if (!hasExactKeys(frame, ['type', 'protocol', 'source', 'inputJSON', 'limits'])) return null;
  if (frame.type !== 'execute' || frame.protocol !== SANDBOX_PROTOCOL) return null;
  if (typeof frame.source !== 'string' || typeof frame.inputJSON !== 'string') return null;
  let limits;
  try { limits = resolveLimits(frame.limits); } catch { return null; }
  if (utf8Length(frame.source) > limits.sourceBytes || utf8Length(frame.inputJSON) > limits.inputBytes) return null;
  return { source: frame.source, inputJSON: frame.inputJSON, limits };
}

// ---- Worker -> host frames ------------------------------------------------

export const RESULT_CODES = Object.freeze([
  'guest-error', 'interrupted', 'out-of-memory', 'stack-overflow', 'output-quota', 'output-type', 'bad-request', 'runtime-failure',
]);

export function readyFrame(runtime) { return { type: 'ready', protocol: SANDBOX_PROTOCOL, runtime }; }
export function resultFrame(output) { return { type: 'result', protocol: SANDBOX_PROTOCOL, ok: true, output }; }
export function errorFrame(code, message) {
  return { type: 'result', protocol: SANDBOX_PROTOCOL, ok: false, code, message: String(message).slice(0, ERROR_MESSAGE_MAX) };
}

const isRuntimeDescriptor = (r) => hasExactKeys(r, ['id', 'version']) && typeof r.id === 'string' && typeof r.version === 'string' && r.id.length <= 64 && r.version.length <= 64;

/** Host-side check of every message a worker posts. Returns null when malformed. */
export function parseWorkerFrame(frame, { outputBytes }) {
  if (frame === null || typeof frame !== 'object') return null;
  if (frame.type === 'ready') {
    if (!hasExactKeys(frame, ['type', 'protocol', 'runtime']) || frame.protocol !== SANDBOX_PROTOCOL || !isRuntimeDescriptor(frame.runtime)) return null;
    return { type: 'ready', runtime: { id: frame.runtime.id, version: frame.runtime.version } };
  }
  if (frame.type === 'result') {
    if (frame.protocol !== SANDBOX_PROTOCOL) return null;
    if (frame.ok === true) {
      if (!hasExactKeys(frame, ['type', 'protocol', 'ok', 'output']) || typeof frame.output !== 'string') return null;
      // Cheap length bound first (UTF-16 units >= UTF-8 bytes / 3), then the exact byte count.
      if (frame.output.length > outputBytes || utf8Length(frame.output) > outputBytes) return { type: 'result', ok: false, code: 'output-quota', message: 'Output exceeds its byte quota' };
      return { type: 'result', ok: true, output: frame.output };
    }
    if (frame.ok === false) {
      if (!hasExactKeys(frame, ['type', 'protocol', 'ok', 'code', 'message'])) return null;
      if (!RESULT_CODES.includes(frame.code) || typeof frame.message !== 'string' || frame.message.length > ERROR_MESSAGE_MAX) return null;
      return { type: 'result', ok: false, code: frame.code, message: frame.message };
    }
  }
  return null;
}
