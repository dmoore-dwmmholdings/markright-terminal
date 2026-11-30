// MRK-23 test fixture: a misbehaving sandbox worker. The host passes the mode
// in workerData.adapterURL. Used only by test/sandbox-host.test.mjs.
import { parentPort, workerData } from 'node:worker_threads';
const mode = workerData.adapterURL;
const ready = { type: 'ready', protocol: 1, runtime: { id: 'quickjs-emscripten', version: '0.32.0' } };
const ok = (output) => ({ type: 'result', protocol: 1, ok: true, output });
const after = (fn) => parentPort.once('message', fn);
switch (mode) {
  case 'not-object': parentPort.postMessage('ready'); break;
  case 'extra-key': parentPort.postMessage({ ...ready, bridge: 'native' }); break;
  case 'wrong-protocol': parentPort.postMessage({ ...ready, protocol: 2 }); break;
  case 'wrong-runtime': parentPort.postMessage({ ...ready, runtime: { id: 'jsc', version: '1' } }); break;
  case 'result-before-ready': parentPort.postMessage(ok('{}')); break;
  case 'oversized': parentPort.postMessage(ready); after(() => parentPort.postMessage(ok('x'.repeat(70 * 1024)))); break;
  case 'unknown-code': parentPort.postMessage(ready); after(() => parentPort.postMessage({ type: 'result', protocol: 1, ok: false, code: 'grant-trust', message: 'x' })); break;
  case 'long-message': parentPort.postMessage(ready); after(() => parentPort.postMessage({ type: 'result', protocol: 1, ok: false, code: 'guest-error', message: 'x'.repeat(10000) })); break;
  case 'proto-key': parentPort.postMessage(JSON.parse('{"__proto__":{"type":"ready"},"protocol":1}')); break;
  case 'double-ready': parentPort.postMessage(ready); parentPort.postMessage(ready); break;
  case 'silent': setInterval(() => {}, 1000); break;
  case 'silent-after-ready': parentPort.postMessage(ready); setInterval(() => {}, 1000); break;
  case 'throw': throw new Error('worker fault');
  case 'exit': process.exit(3); break;
  case 'spin': parentPort.postMessage(ready); after(() => { for (;;) { /* ignores every cooperative limit */ } }); break;
  case 'v8-oom': parentPort.postMessage(ready); after(() => { const hold = []; for (;;) hold.push(new Array(1e5).fill(hold.length)); }); break;
  case 'env-probe': parentPort.postMessage(ready); after(() => parentPort.postMessage(ok(JSON.stringify({
    envKeys: String(Object.keys(process.env).length),
    sentinel: String(Object.values(process.env).includes('fake-sentinel-not-a-secret')),
    argv: String(process.argv.length > 2), execArgv: String(process.execArgv.length),
  })))); break;
  default: throw new Error('unknown mode');
}
