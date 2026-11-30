// MRK-23 / MRK-R11.AC2: the only path from a document script to execution.
//
// A script runs only when all of these hold:
//   1. the trigger is an explicit user run ('user-run'); opening, importing,
//      syncing, restoring, rendering, previewing or exporting never runs code;
//   2. a fresh host-minted 'run-script' activation for this script is presented;
//   3. the local trust store holds a verified grant for this exact digest
//      (source, declared inputs, dependency digests, runtime, host API).
// Output is sanitized before the caller sees it; raw guest strings never escape.

import { sanitizeOutput, OutputRejected } from './output.mjs';
import { normalizeScript } from './trust.mjs';

export const RUN_TRIGGERS = Object.freeze(['user-run']);
export const NEVER_RUN_TRIGGERS = Object.freeze(['open', 'import', 'sync', 'remote-change', 'restore', 'render', 'preview', 'export', 'background']);

export class ExecutionGate {
  #trust; #host; #activation;

  constructor({ trustStore, host, activation }) {
    if (!trustStore || !host || !activation) throw new TypeError('ExecutionGate needs trustStore, host and activation');
    this.#trust = trustStore; this.#host = host; this.#activation = activation;
  }

  /** Never throws. Returns { status: 'disabled' | 'ran' | 'failed', ... }. */
  async run(script, { trigger, activation, inputs, limits } = {}) {
    if (!RUN_TRIGGERS.includes(trigger)) return { status: 'disabled', reason: 'trigger-not-allowed', trigger: String(trigger).slice(0, 32) };
    try { normalizeScript(script); } catch { return { status: 'disabled', reason: 'invalid-script' }; }
    // Check trust before consuming the activation, so an untrusted script
    // does not burn a gesture meant for the trust prompt.
    const trust = await this.#trust.check(script, this.#host.runtime);
    if (!trust.trusted) return { status: 'disabled', reason: trust.reason };
    if (!this.#activation.consume(activation, { purpose: 'run-script', target: script.id })) return { status: 'disabled', reason: 'no-user-activation' };
    const request = { source: script.source, inputs: inputs ?? {} };
    if (limits !== undefined) request.limits = limits;
    const outcome = await this.#host.run(request).result;
    if (outcome.status !== 'ok') return { status: 'failed', outcome };
    try {
      return { status: 'ran', output: sanitizeOutput(outcome.output), digest: trust.digest, timings: outcome.timings };
    } catch (error) {
      if (error instanceof OutputRejected) return { status: 'failed', outcome: { status: 'output-rejected', message: error.message } };
      return { status: 'failed', outcome: { status: 'output-rejected', message: 'Output rejected' } };
    }
  }
}
