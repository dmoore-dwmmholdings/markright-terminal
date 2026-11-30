// MRK-23 / MRK-R11.AC1 adversarial host tests. Every resource test runs with
// small caps (8 MiB guest heap, 48 MiB worker V8 heap) and short deadlines.
import test from 'node:test';
import assert from 'node:assert/strict';
import { Worker } from 'node:worker_threads';
import { once } from 'node:events';
import { SandboxHost } from '../src/sandbox/host.mjs';
import { DEFAULT_LIMITS, HARD_MAXIMUMS, SANDBOX_PROTOCOL, validateExecutionRequest } from '../src/sandbox/protocol.mjs';

const host = new SandboxHost({ maxConcurrent: 4 });
const run = (source, extra = {}) => host.run({ source, ...extra }).result;
const OUT = (v) => `return ${JSON.stringify({ version: '0.1', nodes: [{ kind: 'text', text: v }] })};`;
const hostile = new URL('../fixtures/sandbox/hostile-worker.mjs', import.meta.url);
const hostileRun = (mode, limits) => new SandboxHost({ workerURL: hostile, adapterURL: mode }).run({ source: '', ...(limits ? { limits } : {}) }).result;

test('a well-formed script runs off-thread and returns a bounded JSON string', { timeout: 15000 }, async () => {
  const r = await run('return {version:"0.1",nodes:[{kind:"text",text:String(input.a+1)}]};', { inputs: { a: 41 } });
  assert.equal(r.status, 'ok');
  assert.deepEqual(JSON.parse(r.output), { version: '0.1', nodes: [{ kind: 'text', text: '42' }] });
  assert.deepEqual(r.runtime, { id: 'quickjs-emscripten', version: '0.32.0' });
});

test('infinite loops are interrupted by the CPU quota', { timeout: 15000 }, async () => {
  for (const source of ['while(true){}', 'for(;;){try{for(;;){}}catch(e){}}', 'const o={get x(){for(;;){}}}; return o;']) {
    const r = await run(source);
    assert.equal(r.status, 'error', source);
    assert.equal(r.code, 'interrupted', source);
  }
});

test('the hard wall-clock cap terminates a loop even when the cooperative budget is larger', { timeout: 15000 }, async () => {
  const r = await run('while(true){}', { limits: { cpuMs: 2000, wallMs: 300 } });
  assert.equal(r.status, 'timeout');
  assert.equal(r.phase, 'run');
  assert.ok(r.timings.runMs < 2000, `runMs ${r.timings.runMs}`);
});

test('a worker that ignores every cooperative limit is still killed at wallMs', { timeout: 15000 }, async () => {
  const r = await hostileRun('spin', { wallMs: 300 });
  assert.equal(r.status, 'timeout');
  assert.ok(r.timings.runMs < 2000, `runMs ${r.timings.runMs}`);
});

test('the editor event loop keeps running while a guest spins', { timeout: 15000 }, async () => {
  let ticks = 0, last = performance.now(), maxGap = 0;
  const interval = setInterval(() => { const now = performance.now(); maxGap = Math.max(maxGap, now - last); last = now; ticks++; }, 10);
  try {
    const r = await run('while(true){}', { limits: { cpuMs: 2000, wallMs: 600 } });
    assert.equal(r.status, 'timeout');
  } finally { clearInterval(interval); }
  assert.ok(ticks >= 10, `only ${ticks} ticks`);
  assert.ok(maxGap < 400, `main-thread gap ${Math.round(maxGap)} ms`);
});

test('memory exhaustion hits the guest heap quota, not the editor', { timeout: 15000 }, async () => {
  for (const source of ['return "x".repeat(16*1024*1024).length;', 'let s="x"; for(;;) s+=s;', 'const a=[]; for(let i=0;;i++) a.push({i, s:"y".repeat(256)+i});']) {
    const r = await run(source, { limits: { cpuMs: 1500, wallMs: 3000 } });
    assert.equal(r.status, 'error', source);
    assert.ok(['out-of-memory', 'interrupted'].includes(r.code), `${source}: ${r.code}`);
  }
  const exact = await run('return "x".repeat(16*1024*1024).length;');
  assert.equal(exact.code, 'out-of-memory');
  assert.equal((await run('return typeof ArrayBuffer + typeof Uint8Array;')).output, '"undefinedundefined"');
});

test('a worker that exhausts its own V8 heap is contained as a crash', { timeout: 20000 }, async () => {
  const r = await hostileRun('v8-oom', { wallMs: 5000 });
  assert.equal(r.status, 'crashed');
  assert.equal(r.reason, 'worker-out-of-memory');
  assert.equal((await run(OUT('still alive'))).status, 'ok');
});

test('recursion is bounded by the stack quota', { timeout: 15000 }, async () => {
  for (const source of ['function f(){return f()+1} return f();', 'const a=()=>b(), b=()=>a(); return a();', 'let o={}; for(let i=0;i<1e6;i++) o={o}; return o;']) {
    const r = await run(source);
    assert.equal(r.status, 'error', source);
    assert.ok(['stack-overflow', 'interrupted', 'out-of-memory', 'guest-error'].includes(r.code), `${source}: ${r.code}`);
  }
  assert.equal((await run('function f(n){return n?f(n-1)+1:0} return f(1e6);')).code, 'stack-overflow');
  // Native recursion inside the engine (JSON.stringify of deep nesting) overflows the
  // worker's own stack below QuickJS's stack check. The worker boundary contains it.
  const deep = await run('let o={}; for(let i=0;i<1e4;i++) o={o}; return o;');
  assert.equal(deep.status, 'error');
  assert.ok(['runtime-failure', 'stack-overflow'].includes(deep.code), deep.code);
  assert.equal((await run(OUT('still alive'))).status, 'ok');
});

test('output is bounded inside the guest and again at the host', { timeout: 15000 }, async () => {
  assert.equal((await run('return "x".repeat(70000);')).code, 'output-quota');
  assert.equal((await run('return "x".repeat(2000);', { limits: { outputBytes: 1024 } })).code, 'output-quota');
  const r = await hostileRun('oversized');
  assert.equal(r.status, 'error');
  assert.equal(r.code, 'output-quota');
  assert.equal((await run('return () => 1;')).code, 'output-type');
  assert.equal((await run('return 1n;')).code, 'guest-error');
});

test('the guest realm has no ambient host, network, filesystem, clock or loader', { timeout: 15000 }, async () => {
  const names = JSON.parse((await run('return Object.getOwnPropertyNames(globalThis);')).output);
  for (const banned of ['process', 'require', 'module', 'fetch', 'XMLHttpRequest', 'WebSocket', 'document', 'window', 'navigator', 'std', 'os', 'Date', 'Proxy', 'eval', 'Function', 'ArrayBuffer', 'SharedArrayBuffer', 'Atomics', 'WebAssembly', '__markrightInputJSON', 'setTimeout', 'postMessage']) {
    assert.ok(!names.includes(banned), `guest sees ${banned}`);
  }
  const probe = await run('return [typeof process, typeof require, typeof fetch, typeof Date, typeof Math.random, typeof eval, typeof Function].join();');
  assert.equal(JSON.parse(probe.output), 'undefined,undefined,undefined,undefined,function,undefined,undefined');
  // Dynamic import has no loader; with Promise jobs never run, it stays an unresolved promise.
  assert.equal((await run('const p = import("node:fs"); return typeof p;')).output, '"object"');
  assert.equal((await run('import fs from "node:fs"; return 1;')).code, 'guest-error');
});

test('prototype abuse cannot escape the guest or persist between runs', { timeout: 15000 }, async () => {
  for (const source of [
    'return (function(){}).constructor("return process")();',
    'return (function*(){}).constructor("yield 1");',
    'return (async function(){}).constructor("return 1");',
    'return Reflect.construct(Object.getPrototypeOf(function(){}).constructor, ["return 1"]);',
  ]) assert.equal((await run(source)).status, 'error', source);
  assert.equal((await run('Object.prototype.polluted="yes"; Array.prototype.map=null; JSON.stringify=()=>"{}"; return {a:"b"};')).output, '{"a":"b"}');
  assert.equal(({}).polluted, undefined);
  assert.equal((await run('return typeof ({}).polluted + typeof [].map;')).output, '"undefinedfunction"');
  const frozen = await run('input.a = 2; return input.a;', { inputs: { a: 1 } });
  assert.equal(frozen.code, 'guest-error');
  const toJSON = await run('Object.prototype.toJSON = function(){ for(;;){} }; return {};');
  assert.equal(toJSON.code, 'interrupted');
});

test('malformed execution requests are rejected before any worker starts', async () => {
  const bad = [
    null, 'x', [], {}, { source: 1 }, { source: 'x', extra: 1 }, { source: 'x', limits: { wallMs: 0 } },
    { source: 'x', limits: { wallMs: HARD_MAXIMUMS.wallMs + 1 } }, { source: 'x', limits: { memoryBytes: 1.5 } },
    { source: 'x', limits: { unknown: 1 } }, { source: 'x'.repeat(DEFAULT_LIMITS.sourceBytes + 1) }, { source: 'a\u0000b' },
    { source: 'x', inputs: { f() {} } }, { source: 'x', inputs: { n: 1n } }, { source: 'x', inputs: { n: NaN } },
    { source: 'x', inputs: JSON.parse('{"__proto__":{"x":1}}') }, { source: 'x', inputs: { get g() { return 1; } } },
    { source: 'x', inputs: new Map() }, { source: 'x', inputs: [1, , 3] }, { source: 'x', inputs: { s: Symbol('s') } },
    { source: 'x', inputs: { d: new Date() } }, { source: 'x', inputs: { big: 'x'.repeat(DEFAULT_LIMITS.inputBytes) } },
  ];
  const cyclic = { a: 1 }; cyclic.self = cyclic; bad.push({ source: 'x', inputs: cyclic });
  let deep = {}; for (let i = 0; i < 20; i++) deep = { deep }; bad.push({ source: 'x', inputs: deep });
  for (const request of bad) {
    const r = await host.run(request).result;
    assert.equal(r.status, 'rejected', JSON.stringify(String(request?.source ?? request)).slice(0, 40));
  }
  assert.equal(host.running, 0);
  assert.doesNotThrow(() => validateExecutionRequest({ source: 'x', inputs: { a: [1, 'b', null, true, { c: 1.5 }] } }));
});

test('malformed or unexpected worker messages end the run as a protocol error', { timeout: 30000 }, async () => {
  for (const mode of ['not-object', 'extra-key', 'wrong-protocol', 'result-before-ready', 'unknown-code', 'long-message', 'proto-key', 'double-ready']) {
    const r = await hostileRun(mode);
    assert.equal(r.status, 'protocol-error', mode);
  }
  assert.equal((await hostileRun('wrong-runtime')).reason, 'runtime-mismatch');
  assert.equal((await hostileRun('throw')).status, 'crashed');
  assert.equal((await hostileRun('exit')).status, 'crashed');
  const silent = await hostileRun('silent', { startupMs: 300 });
  assert.deepEqual([silent.status, silent.phase], ['timeout', 'startup']);
  const stuck = await hostileRun('silent-after-ready', { wallMs: 300 });
  assert.deepEqual([stuck.status, stuck.phase], ['timeout', 'run']);
});

test('the real worker answers malformed host frames with an error instead of hanging', { timeout: 30000 }, async () => {
  const frames = [
    null, 'execute', 42, [], {}, { type: 'execute' },
    { type: 'execute', protocol: SANDBOX_PROTOCOL + 1, source: '', inputJSON: '{}', limits: {} },
    { type: 'execute', protocol: SANDBOX_PROTOCOL, source: 1, inputJSON: '{}', limits: {} },
    { type: 'execute', protocol: SANDBOX_PROTOCOL, source: '', inputJSON: '{}', limits: { wallMs: 1e9 } },
    { type: 'execute', protocol: SANDBOX_PROTOCOL, source: '', inputJSON: '{}', limits: {}, bridge: 'native' },
    { type: 'execute', protocol: SANDBOX_PROTOCOL, source: '', inputJSON: 'x'.repeat(DEFAULT_LIMITS.inputBytes + 1), limits: {} },
  ];
  for (const frame of frames) {
    const worker = new Worker(new URL('../src/sandbox/worker.mjs', import.meta.url), { env: {}, resourceLimits: { maxOldGenerationSizeMb: 48 } });
    const guard = setTimeout(() => worker.terminate(), 10000);
    try {
      const [ready] = await once(worker, 'message');
      assert.equal(ready.type, 'ready');
      worker.postMessage(frame);
      const [reply] = await once(worker, 'message');
      assert.equal(reply.ok, false, JSON.stringify(frame)?.slice(0, 60));
      assert.equal(reply.code, 'bad-request');
    } finally { clearTimeout(guard); await worker.terminate(); }
  }
  // A malformed JSON input string reaches the guest only as a string and fails inside it.
  const worker = new Worker(new URL('../src/sandbox/worker.mjs', import.meta.url), { env: {} });
  try {
    await once(worker, 'message');
    worker.postMessage({ type: 'execute', protocol: SANDBOX_PROTOCOL, source: 'return 1;', inputJSON: '{not json', limits: {} });
    const [reply] = await once(worker, 'message');
    assert.deepEqual([reply.ok, reply.code], [false, 'guest-error']);
  } finally { await worker.terminate(); }
});

test('workers receive no app credentials, env values or process arguments', { timeout: 15000 }, async () => {
  process.env.MARKRIGHT_FAKE_CREDENTIAL = 'fake-sentinel-not-a-secret';
  try {
    const r = await hostileRun('env-probe');
    assert.equal(r.status, 'ok');
    assert.deepEqual(JSON.parse(r.output), { envKeys: '0', sentinel: 'false', argv: 'false', execArgv: '0' });
    const guest = await run('return JSON.stringify(Object.getOwnPropertyNames(globalThis).map(n => { try { return n + String(globalThis[n]); } catch (e) { return n; } }));');
    assert.ok(!guest.output.includes('fake-sentinel-not-a-secret'));
  } finally { delete process.env.MARKRIGHT_FAKE_CREDENTIAL; }
});

test('concurrency is bounded and runs can be cancelled', { timeout: 15000 }, async () => {
  const single = new SandboxHost({ maxConcurrent: 1 });
  const first = single.run({ source: 'while(true){}', limits: { cpuMs: 2000, wallMs: 5000 } });
  assert.equal((await single.run({ source: 'return 1;' }).result).status, 'busy');
  first.cancel();
  const r = await first.result;
  assert.equal(r.status, 'cancelled');
  assert.equal(single.running, 0);
  assert.equal((await single.run({ source: 'return 1;' }).result).status, 'ok');
});
