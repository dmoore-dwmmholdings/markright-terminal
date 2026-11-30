// MRK-23: sandbox worker entry. One worker runs exactly one execution, then
// is terminated by the host. It holds no credentials: the host starts it with an empty env, no
// argv/execArgv and V8 resource limits. It never trusts the frames it receives.

import { parentPort, workerData } from 'node:worker_threads';
import { errorFrame, parseExecuteFrame, readyFrame, resultFrame, RESULT_CODES } from './protocol.mjs';

const post = (frame) => parentPort.postMessage(frame);

async function main() {
  const adapterURL = workerData && typeof workerData.adapterURL === 'string' ? workerData.adapterURL : new URL('./quickjs-runtime.mjs', import.meta.url).href;
  let adapter, evaluator;
  try {
    adapter = (await import(adapterURL)).default;
    evaluator = await adapter.load();
  } catch {
    post(errorFrame('runtime-failure', 'Runtime failed to load'));
    return;
  }
  parentPort.once('message', (frame) => {
    const request = parseExecuteFrame(frame);
    if (!request) { post(errorFrame('bad-request', 'Malformed execute frame')); return; }
    let outcome;
    try { outcome = evaluator.evaluate(request); } catch { outcome = { ok: false, code: 'runtime-failure', message: 'Runtime failed' }; }
    if (outcome && outcome.ok === true && typeof outcome.output === 'string') post(resultFrame(outcome.output));
    else if (outcome && outcome.ok === false && RESULT_CODES.includes(outcome.code)) post(errorFrame(outcome.code, outcome.message ?? ''));
    else post(errorFrame('runtime-failure', 'Runtime returned a malformed outcome'));
    // The host terminates this worker once it reads the result.
  });
  post(readyFrame({ id: adapter.id, version: adapter.version }));
}

main();
