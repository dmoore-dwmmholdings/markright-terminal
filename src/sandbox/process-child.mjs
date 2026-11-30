// MRK-60: sandboxed child process entry. One process runs exactly one
// execution and is then killed by the host. It is started under the macOS
// Seatbelt profile from os-sandbox.mjs and the Node permission model, with an
// empty environment, so it has no network, no file writes, no child processes
// and no credentials even if a guest escapes the QuickJS realm into Node.
//
// Wire: the host writes one JSON line (the execute frame) on stdin. The child
// writes JSON lines on fd 3. stdout and stderr are discarded by the host, so
// stray prints can never be mistaken for frames.
//
// argv[2] is the runtime adapter URL (a file inside an allowed read path).

import { writeSync } from 'node:fs';
import { errorFrame, parseExecuteFrame, readyFrame, resultFrame, RESULT_CODES, HARD_MAXIMUMS } from './protocol.mjs';

const FRAME_FD = 3;
const post = (frame) => { try { writeSync(FRAME_FD, `${JSON.stringify(frame)}\n`); } catch { process.exit(70); } };
// The execute frame is bounded by the hard quotas (JSON escaping can expand
// text up to 6x) plus a little framing.
const MAX_EXECUTE_LINE = (HARD_MAXIMUMS.sourceBytes + HARD_MAXIMUMS.inputBytes) * 6 + 4096;

function readOneLine() {
  return new Promise((resolve) => {
    const chunks = [];
    let size = 0;
    const done = (value) => { process.stdin.removeAllListeners('data'); process.stdin.pause(); resolve(value); };
    process.stdin.on('data', (chunk) => {
      const nl = chunk.indexOf(0x0a);
      const part = nl === -1 ? chunk : chunk.subarray(0, nl);
      size += part.length;
      if (size > MAX_EXECUTE_LINE) return done(null);
      chunks.push(part);
      if (nl !== -1) done(Buffer.concat(chunks).toString('utf8'));
    });
    process.stdin.on('end', () => done(null));
  });
}

async function main() {
  const adapterURL = process.argv[2];
  let adapter, evaluator;
  try {
    if (typeof adapterURL !== 'string' || !adapterURL.startsWith('file:')) throw new Error('bad adapter');
    adapter = (await import(adapterURL)).default;
    evaluator = await adapter.load();
  } catch {
    post(errorFrame('runtime-failure', 'Runtime failed to load'));
    return;
  }
  post(readyFrame({ id: adapter.id, version: adapter.version }));
  const line = await readOneLine();
  let frame = null;
  try { frame = line === null ? null : JSON.parse(line); } catch { frame = null; }
  const request = parseExecuteFrame(frame);
  if (!request) { post(errorFrame('bad-request', 'Malformed execute frame')); return; }
  let outcome;
  try { outcome = await evaluator.evaluate(request); } catch { outcome = { ok: false, code: 'runtime-failure', message: 'Runtime failed' }; }
  if (outcome && outcome.ok === true && typeof outcome.output === 'string') post(resultFrame(outcome.output));
  else if (outcome && outcome.ok === false && RESULT_CODES.includes(outcome.code)) post(errorFrame(outcome.code, outcome.message ?? ''));
  else post(errorFrame('runtime-failure', 'Runtime returned a malformed outcome'));
  // The host kills this process once it reads the result.
}

main();
