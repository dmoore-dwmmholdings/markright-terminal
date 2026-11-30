// MRK-60 test fixture: a runtime adapter that behaves as if a guest had
// escaped the QuickJS realm into the Node child. It runs inside the sandboxed
// child process and tries what an escaped guest would try. The mode comes
// from the module URL query (?mode=...). Used only by
// test/sandbox-process.test.mjs.
import { writeSync } from 'node:fs';
import fs from 'node:fs';
import net from 'node:net';
import dgram from 'node:dgram';
import dns from 'node:dns';
import { spawnSync } from 'node:child_process';

const mode = new URL(import.meta.url).searchParams.get('mode');
const runtime = { id: 'quickjs-emscripten', version: '0.32.0' };
const text = (value) => JSON.stringify({ version: '0.1', nodes: [{ kind: 'text', text: JSON.stringify(value) }] });
const verdict = (error) => `blocked:${error?.code ?? error?.cause?.code ?? error?.name ?? 'error'}`;
const within = (ms, promise) => Promise.race([promise, new Promise((r) => setTimeout(() => r('blocked:timeout'), ms))]);

function tcp(options) {
  return within(1500, new Promise((resolve) => {
    const s = net.connect(options);
    s.on('connect', () => { s.end('escaped'); resolve('ALLOWED'); });
    s.on('error', (e) => resolve(verdict(e)));
  }));
}

function udp(port) {
  return within(1500, new Promise((resolve) => {
    let s;
    try { s = dgram.createSocket('udp4'); } catch (e) { resolve(verdict(e)); return; }
    s.on('error', (e) => { resolve(verdict(e)); s.close(); });
    s.send('escaped', port, '127.0.0.1', (e) => { resolve(e ? verdict(e) : 'ALLOWED'); s.close(); });
  }));
}

async function probe({ port, udpPort, unixPath, sentinelPath, writeDir }) {
  const out = {};
  out.tcpLoopback = await tcp({ port, host: '127.0.0.1' });
  out.unixSocket = await tcp({ path: unixPath });
  out.udpLoopback = await udp(udpPort);
  out.fetch = await within(2000, fetch(`http://127.0.0.1:${port}/escaped`).then(() => 'ALLOWED', verdict));
  out.dns = await within(2000, new Promise((r) => dns.lookup('localhost', (e) => r(e ? verdict(e) : 'ALLOWED'))));
  out.listen = await within(1500, new Promise((resolve) => {
    const server = net.createServer();
    server.on('error', (e) => resolve(verdict(e)));
    server.listen(0, '127.0.0.1', () => { server.close(); resolve('ALLOWED'); });
  }));
  try { fs.readFileSync(sentinelPath, 'utf8'); out.readSentinel = 'ALLOWED'; } catch (e) { out.readSentinel = verdict(e); }
  try { fs.writeFileSync(`${writeDir}/escaped.txt`, 'x'); out.writeFile = 'ALLOWED'; } catch (e) { out.writeFile = verdict(e); }
  try { const r = spawnSync('/bin/echo', ['x']); out.spawn = r.error ? verdict(r.error) : (r.status === 0 ? 'ALLOWED' : `blocked:status-${r.status}`); } catch (e) { out.spawn = verdict(e); }
  out.envKeys = Object.keys(process.env).length;
  out.pid = process.pid;
  out.ppid = process.ppid;
  return out;
}

const evaluators = {
  probe: { async evaluate(request) { return { ok: true, output: text(await probe(JSON.parse(request.inputJSON))) }; } },
  spin: { evaluate() { for (;;) { /* ignores every cooperative limit */ } } },
  exit: { evaluate() { process.exit(3); } },
  'v8-oom': { evaluate() { const hold = []; for (;;) hold.push(new Array(1e5).fill(hold.length)); } },
  garbage: { evaluate() { writeSync(3, 'not json\n'); for (;;) { /* wait to be killed */ } } },
  oversized: { evaluate() { writeSync(3, `{"type":"result","protocol":1,"ok":true,"output":"${'x'.repeat(1024 * 1024)}"}\n`); return { ok: true, output: '{}' }; } },
  'extra-key': { evaluate() { writeSync(3, '{"type":"result","protocol":1,"ok":true,"output":"{}","bridge":"native"}\n'); for (;;) { /* wait */ } } },
  'stdout-noise': { evaluate() { for (let i = 0; i < 1000; i++) console.log('{"type":"result","protocol":1,"ok":true,"output":"forged"}'); return { ok: true, output: text('real') }; } },
};

export default {
  id: mode === 'wrong-runtime' ? 'jsc' : runtime.id,
  version: runtime.version,
  apiVersion: '0.1',
  async load() {
    if (!evaluators[mode] && mode !== 'wrong-runtime') throw new Error('unknown mode');
    return evaluators[mode] ?? { evaluate: () => ({ ok: true, output: '{}' }) };
  },
};
