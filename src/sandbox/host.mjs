// MRK-23 / MRK-R11.AC1: sandbox host. Runs each execution in a fresh,
// credential-free worker with a hard wall-clock deadline enforced by
// termination, bounded and validated IPC, and a concurrency quota.
//
// What this is: an off-UI-thread, killable isolation boundary for the guest.
// What it is not: an OS process sandbox or a network-isolation boundary. A
// worker thread shares the editor's process. For OS process and network
// isolation use ProcessSandboxHost (process-host.mjs, MRK-60), which keeps the
// same run() contract. See docs/sandbox-trust-boundary.md.

import { Worker } from 'node:worker_threads';
import {
  makeExecuteFrame, parseWorkerFrame, SandboxInputError, validateExecutionRequest, WORKER_RESOURCE_LIMITS,
} from './protocol.mjs';
import { QUICKJS_RUNTIME_ID, QUICKJS_RUNTIME_VERSION } from './quickjs-runtime.mjs';

const DEFAULT_WORKER_URL = new URL('./worker.mjs', import.meta.url);
const DEFAULT_ADAPTER_URL = new URL('./quickjs-runtime.mjs', import.meta.url).href;

export class SandboxHost {
  #running = 0;
  #maxConcurrent;
  #workerURL;
  #adapterURL;
  #resourceLimits;
  #runtime;

  constructor({ maxConcurrent = 2, workerURL = DEFAULT_WORKER_URL, adapterURL = DEFAULT_ADAPTER_URL, runtime, resourceLimits = WORKER_RESOURCE_LIMITS } = {}) {
    if (!Number.isSafeInteger(maxConcurrent) || maxConcurrent < 1 || maxConcurrent > 8) throw new RangeError('maxConcurrent must be 1..8');
    this.#maxConcurrent = maxConcurrent;
    this.#workerURL = workerURL;
    this.#adapterURL = adapterURL;
    this.#resourceLimits = Object.freeze({ ...resourceLimits });
    this.#runtime = Object.freeze(runtime ?? { id: QUICKJS_RUNTIME_ID, version: QUICKJS_RUNTIME_VERSION });
  }

  /** The runtime this host will accept from its workers (part of trust digests). */
  get runtime() { return this.#runtime; }
  get running() { return this.#running; }

  /**
   * Start one execution. Never throws and the promise never rejects: every
   * guest or worker failure becomes a status. Returns { result, cancel }.
   */
  run(request) {
    let validated;
    try { validated = validateExecutionRequest(request); } catch (error) {
      if (error instanceof SandboxInputError) return settled({ status: 'rejected', code: error.code, message: error.message });
      return settled({ status: 'rejected', code: 'bad-request', message: 'Malformed execution request' });
    }
    if (this.#running >= this.#maxConcurrent) return settled({ status: 'busy' });
    this.#running++;

    const { limits } = validated;
    const started = performance.now();
    let dispatched = 0;
    let state = 'starting';
    let resolve;
    const result = new Promise((r) => { resolve = r; });
    let worker;
    let timer;

    const finish = (outcome) => {
      if (state === 'done') return;
      state = 'done';
      clearTimeout(timer);
      this.#running--;
      if (worker) {
        worker.removeAllListeners('message');
        worker.terminate().catch(() => {});
      }
      const now = performance.now();
      resolve(Object.freeze({ ...outcome, timings: Object.freeze({ totalMs: Math.round(now - started), runMs: dispatched ? Math.round(now - dispatched) : 0 }) }));
    };

    try {
      worker = new Worker(this.#workerURL, {
        env: {},             // no app credentials or env values reach the worker
        argv: [],
        execArgv: [],
        workerData: { adapterURL: this.#adapterURL },
        resourceLimits: this.#resourceLimits,
        stdout: true,        // piped and discarded, never shown in the editor
        stderr: true,
        trackUnmanagedFds: true,
      });
    } catch {
      finish({ status: 'crashed', reason: 'worker-start-failed' });
      return { result, cancel() {} };
    }
    worker.stdout.resume();
    worker.stderr.resume();

    timer = setTimeout(() => finish({ status: 'timeout', phase: 'startup' }), limits.startupMs);

    worker.on('message', (raw) => {
      const frame = parseWorkerFrame(raw, limits);
      if (!frame) return finish({ status: 'protocol-error', reason: 'malformed-frame' });
      if (state === 'starting' && frame.type === 'ready') {
        if (frame.runtime.id !== this.#runtime.id || frame.runtime.version !== this.#runtime.version) {
          return finish({ status: 'protocol-error', reason: 'runtime-mismatch' });
        }
        state = 'running';
        clearTimeout(timer);
        dispatched = performance.now();
        timer = setTimeout(() => finish({ status: 'timeout', phase: 'run' }), limits.wallMs);
        worker.postMessage(makeExecuteFrame(validated));
        return;
      }
      if (frame.type === 'result' && (state === 'running' || (state === 'starting' && !frame.ok && frame.code === 'runtime-failure'))) {
        return finish(frame.ok ? { status: 'ok', output: frame.output, runtime: this.#runtime } : { status: 'error', code: frame.code, message: frame.message });
      }
      return finish({ status: 'protocol-error', reason: 'unexpected-frame' });
    });
    worker.on('messageerror', () => finish({ status: 'protocol-error', reason: 'undeserializable-frame' }));
    worker.on('error', (error) => finish({ status: 'crashed', reason: error?.code === 'ERR_WORKER_OUT_OF_MEMORY' ? 'worker-out-of-memory' : 'worker-error' }));
    worker.on('exit', () => finish({ status: 'crashed', reason: 'worker-exited' }));

    return { result, cancel: () => finish({ status: 'cancelled' }) };
  }
}

function settled(outcome) {
  return { result: Promise.resolve(Object.freeze({ ...outcome, timings: Object.freeze({ totalMs: 0, runMs: 0 }) })), cancel() {} };
}
