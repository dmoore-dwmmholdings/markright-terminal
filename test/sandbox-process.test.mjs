// MRK-60 / MRK-R11.AC1: OS process sandbox and network isolation.
//
// The hostile adapter fixture stands in for a guest that has escaped QuickJS
// into the Node child. Each probe is run three ways: with both layers (the
// default), with Seatbelt alone and with the Node permission model alone. The
// last one is the control: it shows the probes really do reach the network
// when the OS boundary is missing, so a "blocked" result is not a test bug.
import test from 'node:test';
import assert from 'node:assert/strict';
import net from 'node:net';
import dgram from 'node:dgram';
import { mkdtempSync, rmSync, writeFileSync, existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { ProcessSandboxHost } from '../src/sandbox/process-host.mjs';
import { macosSeatbeltProfile, OSSandboxUnavailable } from '../src/sandbox/os-sandbox.mjs';
import { UserActivation } from '../src/sandbox/activation.mjs';
import { TrustStore } from '../src/sandbox/trust.mjs';
import { ExecutionGate } from '../src/sandbox/gate.mjs';

const darwin = { skip: process.platform !== 'darwin' && 'the OS sandbox is implemented for macOS only' };
const fixtures = new URL('../fixtures/sandbox/', import.meta.url);
const adapter = (mode) => new URL(`hostile-adapter.mjs?mode=${mode}`, fixtures).href;
const hostileHost = (mode, extra = {}) => new ProcessSandboxHost({ adapterURL: adapter(mode), ...extra });
const OUT = 'return {version:"0.1",nodes:[{kind:"text",text:String(input.a+1)}]};';

async function listeners() {
  const dir = mkdtempSync(join(tmpdir(), 'mrk60-'));
  const seen = { tcp: 0, unix: 0, udp: 0 };
  const tcp = net.createServer((s) => { seen.tcp++; s.destroy(); });
  await new Promise((r) => tcp.listen(0, '127.0.0.1', r));
  const unixPath = join(dir, 'u.sock');
  const unix = net.createServer((s) => { seen.unix++; s.destroy(); });
  await new Promise((r) => unix.listen(unixPath, r));
  const udp = dgram.createSocket('udp4');
  udp.on('message', () => { seen.udp++; });
  await new Promise((r) => udp.bind(0, '127.0.0.1', r));
  const sentinelPath = join(dir, 'credential-sentinel.txt');
  writeFileSync(sentinelPath, 'fake-sentinel-not-a-secret');
  const inputs = { port: tcp.address().port, udpPort: udp.address().port, unixPath, sentinelPath, writeDir: dir };
  const close = () => { tcp.close(); unix.close(); udp.close(); rmSync(dir, { recursive: true, force: true }); };
  return { dir, seen, inputs, close };
}

async function probe(extra) {
  const l = await listeners();
  try {
    const r = await hostileHost('probe', extra).run({ source: '', inputs: l.inputs, limits: { wallMs: 5000 } }).result;
    assert.equal(r.status, 'ok', JSON.stringify(r));
    const report = JSON.parse(JSON.parse(r.output).nodes[0].text);
    await new Promise((res) => setTimeout(res, 100)); // let late packets land
    return { report, seen: { ...l.seen }, wrote: existsSync(join(l.dir, 'escaped.txt')) };
  } finally { l.close(); }
}

const NETWORK = ['tcpLoopback', 'unixSocket', 'udpLoopback', 'fetch', 'dns', 'listen'];
const LOCAL = ['readSentinel', 'writeFile', 'spawn'];

test('a script runs in a separate, OS-sandboxed process and returns its output', { ...darwin, timeout: 20000 }, async () => {
  const host = new ProcessSandboxHost();
  assert.equal(host.isolation, 'macos-seatbelt/1');
  const r = await host.run({ source: OUT, inputs: { a: 41 } }).result;
  assert.equal(r.status, 'ok', JSON.stringify(r));
  assert.deepEqual(JSON.parse(r.output), { version: '0.1', nodes: [{ kind: 'text', text: '42' }] });
  assert.equal(r.isolation, 'macos-seatbelt/1');
});

test('an escaped guest has no network, no file access and cannot start processes', { ...darwin, timeout: 30000 }, async () => {
  const { report, seen, wrote } = await probe({});
  for (const name of [...NETWORK, ...LOCAL]) assert.match(report[name], /^blocked:/, `${name}: ${report[name]}`);
  assert.deepEqual(seen, { tcp: 0, unix: 0, udp: 0 });
  assert.equal(wrote, false);
  assert.equal(report.envKeys, 0);
  assert.notEqual(report.pid, process.pid);
  assert.equal(report.ppid, process.pid);
});

test('Seatbelt alone blocks network, files and processes at the kernel', { ...darwin, timeout: 30000 }, async () => {
  const { report, seen, wrote } = await probe({ unsafeDisableNodePermissionForTests: true });
  for (const name of [...NETWORK, ...LOCAL]) assert.match(report[name], /^blocked:/, `${name}: ${report[name]}`);
  for (const name of ['tcpLoopback', 'unixSocket', 'udpLoopback', 'listen', 'readSentinel', 'writeFile', 'spawn']) assert.equal(report[name], 'blocked:EPERM', name);
  assert.deepEqual(seen, { tcp: 0, unix: 0, udp: 0 });
  assert.equal(wrote, false);
});

test('control: without Seatbelt the same probes reach the network (Node permissions do not cover it)', { ...darwin, timeout: 30000 }, async () => {
  const { report, seen } = await probe({ unsafeDisableSeatbeltForTests: true });
  assert.equal(report.tcpLoopback, 'ALLOWED');
  assert.equal(report.udpLoopback, 'ALLOWED');
  assert.ok(seen.tcp >= 1 && seen.udp >= 1, JSON.stringify(seen));
  for (const name of LOCAL) assert.equal(report[name], 'blocked:ERR_ACCESS_DENIED', name);
});

test('the real QuickJS runtime keeps its quotas inside the process sandbox', { ...darwin, timeout: 30000 }, async () => {
  const host = new ProcessSandboxHost();
  const loop = await host.run({ source: 'while(true){}' }).result;
  assert.deepEqual([loop.status, loop.code], ['error', 'interrupted']);
  const oom = await host.run({ source: 'return "x".repeat(16*1024*1024).length;' }).result;
  assert.equal(oom.status, 'error');
  assert.ok(['out-of-memory', 'interrupted'].includes(oom.code), oom.code);
  const deep = await host.run({ source: 'let a=[]; for(let i=0;i<10000;i++) a=[a]; return JSON.stringify(a);', limits: { wallMs: 3000 } }).result;
  assert.notEqual(deep.status, 'ok');
  const after = await host.run({ source: OUT, inputs: { a: 1 } }).result;
  assert.equal(after.status, 'ok');
});

test('a process that ignores every cooperative limit is killed at wallMs', { ...darwin, timeout: 20000 }, async () => {
  const r = await hostileHost('spin').run({ source: '', limits: { wallMs: 400 } }).result;
  assert.deepEqual([r.status, r.phase], ['timeout', 'run']);
  assert.ok(r.timings.runMs < 2000, `runMs ${r.timings.runMs}`);
});

test('the editor event loop keeps running while a sandboxed process spins', { ...darwin, timeout: 20000 }, async () => {
  let ticks = 0, last = performance.now(), maxGap = 0;
  const interval = setInterval(() => { const now = performance.now(); maxGap = Math.max(maxGap, now - last); last = now; ticks++; }, 10);
  try {
    const r = await hostileHost('spin').run({ source: '', limits: { wallMs: 600 } }).result;
    assert.equal(r.status, 'timeout');
  } finally { clearInterval(interval); }
  assert.ok(ticks >= 10, `only ${ticks} ticks`);
  assert.ok(maxGap < 400, `gap ${Math.round(maxGap)} ms`);
});

test('crashes, V8 heap exhaustion and bad frames end the run without touching the host', { ...darwin, timeout: 60000 }, async () => {
  const cases = {
    exit: ['crashed'],
    'v8-oom': ['crashed'],
    garbage: ['protocol-error'],
    oversized: ['protocol-error'],
    'extra-key': ['protocol-error'],
    'wrong-runtime': ['protocol-error'],
  };
  for (const [mode, statuses] of Object.entries(cases)) {
    const r = await hostileHost(mode).run({ source: '', limits: { wallMs: 5000 } }).result;
    assert.ok(statuses.includes(r.status), `${mode}: ${JSON.stringify(r)}`);
  }
  const noisy = await hostileHost('stdout-noise').run({ source: '' }).result;
  assert.equal(noisy.status, 'ok');
  assert.equal(JSON.parse(JSON.parse(noisy.output).nodes[0].text), 'real');
});

test('cancel kills the process and the concurrency quota holds', { ...darwin, timeout: 20000 }, async () => {
  const host = hostileHost('spin', { maxConcurrent: 1 });
  const first = host.run({ source: '', limits: { wallMs: 5000 } });
  assert.equal((await host.run({ source: '' }).result).status, 'busy');
  first.cancel();
  assert.equal((await first.result).status, 'cancelled');
  assert.equal(host.running, 0);
});

test('fails closed: no OS sandbox means no run', { timeout: 10000 }, async () => {
  const missing = new ProcessSandboxHost({ sandboxExecPath: '/nonexistent/sandbox-exec' });
  assert.equal(missing.isolation, null);
  const r = await missing.run({ source: OUT, inputs: { a: 1 } }).result;
  assert.deepEqual([r.status, r.code], ['rejected', 'os-sandbox-unavailable']);
  const badPath = new ProcessSandboxHost({ readPaths: ['/nonexistent-mrk60-path'] });
  assert.equal((await badPath.run({ source: OUT }).result).code, 'os-sandbox-unavailable');
  assert.equal((await new ProcessSandboxHost().run({ source: 1 }).result).status, 'rejected');
});

test('the Seatbelt profile is deny-by-default and refuses unsafe path text', () => {
  const profile = macosSeatbeltProfile({ nodePath: '/opt/node/bin/node', readPaths: ['/app/sandbox'] });
  const lines = profile.split('\n');
  assert.equal(lines[1], '(deny default)');
  assert.ok(lines.includes('(deny network*)'));
  assert.ok(!/allow network|allow file-write|allow process-fork|allow mach|allow iokit/.test(profile), profile);
  assert.ok(profile.includes('(allow process-exec (literal "/opt/node/bin/node"))'));
  for (const bad of ['/a"b', '/a\\b', 'relative', '/a\nb', '/a)(allow default)("']) {
    assert.throws(() => macosSeatbeltProfile({ nodePath: '/opt/node', readPaths: [bad] }), OSSandboxUnavailable, JSON.stringify(bad));
  }
});

test('end to end: the execution gate runs a trusted script in the process sandbox', { ...darwin, timeout: 20000 }, async () => {
  const activation = new UserActivation();
  const trust = await TrustStore.create({ activation });
  const host = new ProcessSandboxHost();
  const gate = new ExecutionGate({ trustStore: trust, host, activation });
  const s = { id: 'doc-1#calc', source: 'return {version:"0.1",nodes:[{kind:"text",text:"hi " + input.name}]};', dependencies: [], declaredInputs: ['name'] };
  assert.equal((await gate.run(s, { trigger: 'user-run', activation: activation.mint({ purpose: 'run-script', target: s.id }) })).reason, 'never-trusted');
  await trust.grant(s, host.runtime, activation.mint({ purpose: 'trust-script', target: s.id }));
  const r = await gate.run(s, { trigger: 'user-run', activation: activation.mint({ purpose: 'run-script', target: s.id }), inputs: { name: '<b>Ada</b>' } });
  assert.equal(r.status, 'ran', JSON.stringify(r));
  assert.deepEqual(r.output.nodes, [{ kind: 'text', text: 'hi <b>Ada</b>' }]);
});
