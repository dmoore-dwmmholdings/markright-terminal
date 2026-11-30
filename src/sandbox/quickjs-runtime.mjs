// MRK-23: QuickJS runtime adapter (ADR 0006 decision 4: desktop QuickJS,
// quickjs-emscripten 0.32.0, in a killable worker). Runs inside the worker.
//
// Placeholder language profile until MRK-22: the source is a function body
// that receives `input` (parsed from the host's JSON string) and returns a
// JSON-serializable value. The wrapper is NOT a security boundary: the guest
// realm holds nothing privileged, and the host validates the returned string.

import { getQuickJS } from 'quickjs-emscripten';
import { HOST_API_VERSION } from './protocol.mjs';
import { defineRuntimeAdapter } from './runtime-interface.mjs';

export const QUICKJS_RUNTIME_ID = 'quickjs-emscripten';
export const QUICKJS_RUNTIME_VERSION = '0.32.0';

// Intrinsics: no Date (clock), no Proxy, no TypedArrays/ArrayBuffer (large
// raw allocations). Promise stays on because QuickJS aborts runtime teardown
// when import() runs without it; pending jobs are never executed (inert).
// Eval must stay on for the host to compile the guest; the prelude removes
// the guest-visible eval and Function constructors.
const INTRINSICS = Object.freeze({
  BaseObjects: true, Date: false, Eval: true, StringNormalize: true, RegExp: true, JSON: true,
  Proxy: false, MapSet: true, TypedArrays: false, Promise: true, BigInt: true,
});

const INPUT_GLOBAL = '__markrightInputJSON';

function wrap(source, outputUnits) {
  return `"use strict";
const __mr = (() => {
  const stringify = JSON.stringify, parse = JSON.parse, freeze = Object.freeze, define = Object.defineProperty, getProto = Object.getPrototypeOf;
  const raw = globalThis.${INPUT_GLOBAL};
  delete globalThis.${INPUT_GLOBAL};
  for (const f of [function(){}, function*(){}, async function(){}, async function*(){}]) define(getProto(f), 'constructor', { value: undefined, writable: false, configurable: false });
  delete globalThis.eval; delete globalThis.Function;
  const deepFreeze = (v) => { if (v && typeof v === 'object') { for (const k of Object.keys(v)) deepFreeze(v[k]); freeze(v); } return v; };
  return { stringify, input: deepFreeze(parse(raw)) };
})();
const __out = __mr.stringify((function (input) {
${source}
}).call(undefined, __mr.input));
if (typeof __out !== 'string') throw new TypeError('markright: script result is not JSON-serializable');
if (__out.length > ${outputUnits}) throw new RangeError('markright: output quota exceeded');
__out;`;
}

function classify(error) {
  // QuickJS throws a bare null for some allocation failures; a guest can also
  // throw null itself, so this stays a guest error rather than a claimed OOM.
  if (error === null || error === undefined) return { code: 'guest-error', message: 'Script threw a non-error value (QuickJS reports some allocation failures this way)' };
  const name = error && typeof error === 'object' ? String(error.name ?? '') : '';
  const message = error && typeof error === 'object' ? String(error.message ?? '') : String(error);
  if (/interrupted/i.test(message)) return { code: 'interrupted', message: 'Script interrupted by CPU quota' };
  if (/out of memory|string too long|array too long/i.test(message)) return { code: 'out-of-memory', message: 'Script exceeded memory quota' };
  if (/stack overflow|call stack/i.test(message)) return { code: 'stack-overflow', message: 'Script exceeded recursion quota' };
  if (/^markright: output quota/.test(message)) return { code: 'output-quota', message: 'Output exceeds its quota' };
  if (/^markright: script result/.test(message)) return { code: 'output-type', message: 'Script result is not JSON-serializable' };
  return { code: 'guest-error', message: `${name || 'Error'}: ${message}`.slice(0, 256) };
}

export default defineRuntimeAdapter({
  id: QUICKJS_RUNTIME_ID,
  version: QUICKJS_RUNTIME_VERSION,
  apiVersion: HOST_API_VERSION,
  async load() {
    const engine = await getQuickJS();
    return {
      evaluate({ source, inputJSON, limits }) {
        const runtime = engine.newRuntime();
        runtime.setMemoryLimit(limits.memoryBytes);
        runtime.setMaxStackSize(limits.stackBytes);
        let polls = 0;
        const deadline = performance.now() + limits.cpuMs;
        runtime.setInterruptHandler(() => ++polls > limits.interruptPolls || performance.now() > deadline);
        // No module loader is installed: import() and static imports fail.
        const vm = runtime.newContext({ intrinsics: INTRINSICS });
        // A RangeError from the host engine (native recursion inside QuickJS's
        // C code, e.g. JSON.stringify of deeply nested data) propagates out of
        // evalCode; the worker reports it as runtime-failure and is discarded.
        try {
          const input = vm.newString(inputJSON);
          vm.setProp(vm.global, INPUT_GLOBAL, input);
          input.dispose();
          const result = vm.evalCode(wrap(source, limits.outputBytes), 'markright-script.js', { type: 'global', strict: true });
          if (result.error) {
            let dumped;
            try { dumped = vm.dump(result.error); } catch { dumped = { message: 'unreadable guest error' }; }
            result.error.dispose();
            return { ok: false, ...classify(dumped) };
          }
          try {
            if (vm.typeof(result.value) !== 'string') return { ok: false, code: 'output-type', message: 'Script result is not a string' };
            return { ok: true, output: vm.getString(result.value) };
          } finally { result.value.dispose(); }
        } finally {
          // Pending Promise jobs are discarded, never run. Teardown can abort
          // the WASM module on hostile states; the worker exits after one run
          // anyway, so a failed teardown is contained there.
          try { vm.dispose(); runtime.dispose(); } catch { /* contained in the worker */ }
        }
      },
    };
  },
});
