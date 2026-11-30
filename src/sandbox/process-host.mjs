// MRK-60 / MRK-R11.AC1: process-isolated sandbox host.
//
// Same contract as SandboxHost (run() never rejects, every outcome is a frozen
// status), but each run gets a fresh OS process instead of a worker thread:
//
//   sandbox-exec -p <deny-default Seatbelt profile>
//     node --permission --allow-fs-read=<runtime paths> ... process-child.mjs
//
// - Network: denied by the kernel (Seatbelt), for every API including raw
//   sockets, DNS, fetch and Unix sockets. Node's permission model does not
//   cover network in Node 24, so this boundary is Seatbelt alone.
// - Files: reads only the Node binary, system libraries and the runtime's own
//   read-only paths; no writes anywhere. Enforced twice (Seatbelt and Node).
// - Processes: no fork, no exec, no workers, no addons, no inspector.
// - Credentials: empty environment, no argv beyond the adapter URL, and the
//   editor's memory is in another address space.
// - Memory: V8 old space capped by flag; QuickJS linear memory capped by the
//   QuickJS allocator. An OS-level RSS cap is not enforced (open gate).
// - Time: the host SIGKILLs the process at the wall limit.
//
// Fails closed: on a platform without an implemented OS sandbox, or when the
// profile cannot be built, run() returns { status: 'rejected',
// code: 'os-sandbox-unavailable' } and nothing is started.

import { spawn } from 'node:child_process';
import { dirname, sep } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseWorkerFrame, SandboxInputError, validateExecutionRequest, makeExecuteFrame, WORKER_RESOURCE_LIMITS } from './protocol.mjs';
import { canonicalPath, macosSeatbeltProfile, osSandboxProblem, OSSandboxUnavailable, SANDBOX_EXEC_PATH, OS_SANDBOX_ID } from './os-sandbox.mjs';
import { QUICKJS_RUNTIME_ID, QUICKJS_RUNTIME_VERSION } from './quickjs-runtime.mjs';

const SANDBOX_DIR = dirname(fileURLToPath(import.meta.url));
const CHILD_ENTRY = `${SANDBOX_DIR}${sep}process-child.mjs`;
const DEFAULT_ADAPTER_URL = new URL('./quickjs-runtime.mjs', import.meta.url).href;
const QUICKJS_PACKAGES = ['quickjs-emscripten', 'quickjs-emscripten-core', '@jitl'];

/** The node_modules directory that serves quickjs-emscripten to this module. */
function quickjsReadPaths() {
  const resolved = fileURLToPath(import.meta.resolve('quickjs-emscripten'));
  const marker = `${sep}node_modules${sep}`;
  const at = resolved.lastIndexOf(`${marker}quickjs-emscripten`);
  if (at === -1) throw new OSSandboxUnavailable('Cannot locate the QuickJS runtime package');
  const root = resolved.slice(0, at + marker.length);
  return QUICKJS_PACKAGES.map((name) => `${root}${name}`);
}

export class ProcessSandboxHost {
  #running = 0;
  #maxConcurrent;
  #adapterURL;
  #runtime;
  #readPaths;
  #nodePath;
  #sandboxExecPath;
  #seatbelt;
  #nodePermission;
  #maxOldSpaceMb;
  #problem = null;
  #profile = null;

  constructor({
    maxConcurrent = 2, adapterURL = DEFAULT_ADAPTER_URL, runtime, readPaths = [],
    nodePath = process.execPath, sandboxExecPath = SANDBOX_EXEC_PATH,
    maxOldSpaceMb = WORKER_RESOURCE_LIMITS.maxOldGenerationSizeMb,
    // Test-only controls. They exist so tests can show that each layer, on
    // its own, blocks what it claims to; production callers never pass them.
    unsafeDisableSeatbeltForTests = false, unsafeDisableNodePermissionForTests = false,
  } = {}) {
    if (!Number.isSafeInteger(maxConcurrent) || maxConcurrent < 1 || maxConcurrent > 8) throw new RangeError('maxConcurrent must be 1..8');
    if (!Number.isSafeInteger(maxOldSpaceMb) || maxOldSpaceMb < 16 || maxOldSpaceMb > 256) throw new RangeError('maxOldSpaceMb must be 16..256');
    this.#maxConcurrent = maxConcurrent;
    this.#adapterURL = String(adapterURL);
    this.#runtime = Object.freeze(runtime ?? { id: QUICKJS_RUNTIME_ID, version: QUICKJS_RUNTIME_VERSION });
    this.#sandboxExecPath = sandboxExecPath;
    this.#seatbelt = !unsafeDisableSeatbeltForTests;
    this.#nodePermission = !unsafeDisableNodePermissionForTests;
    this.#maxOldSpaceMb = maxOldSpaceMb;
    try {
      const problem = this.#seatbelt ? osSandboxProblem({ sandboxExecPath }) : null;
      if (problem) throw new OSSandboxUnavailable(problem);
      if (!this.#adapterURL.startsWith('file:')) throw new OSSandboxUnavailable('Adapter must be a file URL');
      this.#nodePath = canonicalPath(nodePath);
      const adapterDir = dirname(fileURLToPath(this.#adapterURL));
      const paths = new Set([SANDBOX_DIR, adapterDir, ...quickjsReadPaths(), ...readPaths].map(canonicalPath));
      this.#readPaths = Object.freeze([...paths]);
      if (this.#seatbelt) this.#profile = macosSeatbeltProfile({ nodePath: this.#nodePath, readPaths: this.#readPaths });
    } catch (error) {
      this.#problem = error instanceof OSSandboxUnavailable ? error.message : 'OS sandbox could not be prepared';
    }
  }

  get runtime() { return this.#runtime; }
  get running() { return this.#running; }
  /** 'macos-seatbelt/1' when runs are OS-sandboxed, null when the host refuses to run. */
  get isolation() { return this.#problem ? null : (this.#seatbelt ? OS_SANDBOX_ID : 'node-permission-only (test)'); }
  get problem() { return this.#problem; }
  /** The exact Seatbelt profile every run uses (for review and tests). */
  get profile() { return this.#profile; }

  #argv() {
    const node = [];
    if (this.#nodePermission) {
      node.push('--permission');
      for (const p of this.#readPaths) node.push(`--allow-fs-read=${p}`);
    }
    node.push(`--max-old-space-size=${this.#maxOldSpaceMb}`, '--max-semi-space-size=4', '--disable-proto=throw', '--no-warnings', CHILD_ENTRY, this.#adapterURL);
    if (!this.#seatbelt) return { file: this.#nodePath, args: node };
    return { file: this.#sandboxExecPath, args: ['-p', this.#profile, this.#nodePath, ...node] };
  }

  /** Start one execution. Never throws; the promise never rejects. Returns { result, cancel }. */
  run(request) {
    if (this.#problem) return settled({ status: 'rejected', code: 'os-sandbox-unavailable', message: this.#problem });
    let validated;
    try { validated = validateExecutionRequest(request); } catch (error) {
      if (error instanceof SandboxInputError) return settled({ status: 'rejected', code: error.code, message: error.message });
      return settled({ status: 'rejected', code: 'bad-request', message: 'Malformed execution request' });
    }
    if (this.#running >= this.#maxConcurrent) return settled({ status: 'busy' });
    this.#running++;

    const { limits } = validated;
    const maxFrame = limits.outputBytes * 6 + 4096;
    const started = performance.now();
    let dispatched = 0;
    let state = 'starting';
    let resolve;
    const result = new Promise((r) => { resolve = r; });
    let child;
    let timer;
    let pending = [];
    let pendingSize = 0;

    const finish = (outcome) => {
      if (state === 'done') return;
      state = 'done';
      clearTimeout(timer);
      this.#running--;
      if (child) {
        child.stdio[3]?.removeAllListeners('data');
        try { child.kill('SIGKILL'); } catch { /* already gone */ }
      }
      const now = performance.now();
      resolve(Object.freeze({ ...outcome, timings: Object.freeze({ totalMs: Math.round(now - started), runMs: dispatched ? Math.round(now - dispatched) : 0 }) }));
    };

    const onFrame = (raw) => {
      let parsed;
      try { parsed = JSON.parse(raw); } catch { return finish({ status: 'protocol-error', reason: 'malformed-frame' }); }
      const frame = parseWorkerFrame(parsed, limits);
      if (!frame) return finish({ status: 'protocol-error', reason: 'malformed-frame' });
      if (state === 'starting' && frame.type === 'ready') {
        if (frame.runtime.id !== this.#runtime.id || frame.runtime.version !== this.#runtime.version) return finish({ status: 'protocol-error', reason: 'runtime-mismatch' });
        state = 'running';
        clearTimeout(timer);
        dispatched = performance.now();
        timer = setTimeout(() => finish({ status: 'timeout', phase: 'run' }), limits.wallMs);
        child.stdin.end(`${JSON.stringify(makeExecuteFrame(validated))}\n`);
        return;
      }
      if (frame.type === 'result' && (state === 'running' || (state === 'starting' && !frame.ok && frame.code === 'runtime-failure'))) {
        return finish(frame.ok ? { status: 'ok', output: frame.output, runtime: this.#runtime, isolation: this.isolation } : { status: 'error', code: frame.code, message: frame.message });
      }
      return finish({ status: 'protocol-error', reason: 'unexpected-frame' });
    };

    try {
      const { file, args } = this.#argv();
      child = spawn(file, args, {
        cwd: SANDBOX_DIR,
        env: {},                        // no app credentials or env values
        stdio: ['pipe', 'ignore', 'ignore', 'pipe'],
        detached: false,
        windowsHide: true,
      });
    } catch {
      finish({ status: 'crashed', reason: 'process-start-failed' });
      return { result, cancel() {} };
    }
    child.on('error', () => finish({ status: 'crashed', reason: 'process-start-failed' }));
    child.stdin.on('error', () => {});
    child.on('exit', (code, signal) => finish({ status: 'crashed', reason: 'process-exited', exitCode: code, signal }));

    timer = setTimeout(() => finish({ status: 'timeout', phase: 'startup' }), limits.startupMs);

    child.stdio[3].on('data', (chunk) => {
      let start = 0;
      for (;;) {
        const nl = chunk.indexOf(0x0a, start);
        const part = nl === -1 ? chunk.subarray(start) : chunk.subarray(start, nl);
        pendingSize += part.length;
        if (pendingSize > maxFrame) return finish({ status: 'protocol-error', reason: 'oversized-frame' });
        pending.push(part);
        if (nl === -1) return;
        const line = Buffer.concat(pending).toString('utf8');
        pending = []; pendingSize = 0;
        onFrame(line);
        if (state === 'done') return;
        start = nl + 1;
      }
    });
    child.stdio[3].on('error', () => finish({ status: 'crashed', reason: 'process-pipe-error' }));

    return { result, cancel: () => finish({ status: 'cancelled' }) };
  }
}

function settled(outcome) {
  return { result: Promise.resolve(Object.freeze({ ...outcome, timings: Object.freeze({ totalMs: 0, runMs: 0 }) })), cancel() {} };
}

