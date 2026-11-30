// MRK-23: the minimal runtime interface the MRK-22 scripting contract plugs into.
//
// A runtime adapter is a module that runs INSIDE the sandbox worker. It owns
// the language profile (MRK-22 / MRK-R10) and nothing else. The host owns
// trust, quotas enforced from outside, the hard deadline, the wire protocol
// and output sanitizing, so a profile change cannot weaken them.
//
// Adapter module shape (default export of defineRuntimeAdapter):
//   id, version          identify the runtime; both are part of the trust digest
//   apiVersion           host API version it implements (HOST_API_VERSION)
//   async load()      -> evaluator
//   evaluator.evaluate({ source, inputJSON, limits })
//                     -> { ok: true, output: string }
//                      | { ok: false, code: RESULT_CODES[n], message: string }
//
// Contract an adapter must keep:
// - No host functions, module loader, filesystem, network, clock or native
//   handle is exposed to guest code. Inputs arrive as one JSON string.
// - A fresh isolated guest realm per evaluate call; no state reuse.
// - Enforce limits.memoryBytes, limits.stackBytes and limits.cpuMs inside the
//   guest where the engine allows; the host enforces wallMs by termination.
// - Return the guest result as one string (bounded JSON). The host validates
//   and sanitizes it again; adapters are never trusted to have done so.

import { HOST_API_VERSION, RESULT_CODES } from './protocol.mjs';

export function defineRuntimeAdapter({ id, version, apiVersion, load }) {
  if (typeof id !== 'string' || !/^[a-z0-9][a-z0-9.-]{0,63}$/.test(id)) throw new TypeError('Runtime id must be a short lowercase identifier');
  if (typeof version !== 'string' || version.length < 1 || version.length > 64) throw new TypeError('Runtime version must be a short string');
  if (apiVersion !== HOST_API_VERSION) throw new TypeError(`Runtime must implement host API ${HOST_API_VERSION}`);
  if (typeof load !== 'function') throw new TypeError('Runtime needs load()');
  return Object.freeze({ id, version, apiVersion, load });
}

export function isResultCode(code) { return RESULT_CODES.includes(code); }
