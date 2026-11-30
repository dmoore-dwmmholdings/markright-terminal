// MRK-23 / MRK-R11.AC2 adversarial trust and execution-gate tests.
import test from 'node:test';
import assert from 'node:assert/strict';
import { UserActivation } from '../src/sandbox/activation.mjs';
import { MemoryTrustStorage, TrustStore, scriptDigest, sha256 } from '../src/sandbox/trust.mjs';
import { ExecutionGate, NEVER_RUN_TRIGGERS } from '../src/sandbox/gate.mjs';
import { SandboxHost } from '../src/sandbox/host.mjs';

const RUNTIME = Object.freeze({ id: 'quickjs-emscripten', version: '0.32.0' });
const dep = async (text) => ({ id: 'data/registers', digest: await sha256(text) });
const script = async (over = {}) => ({
  id: 'doc-1#calc', source: 'return {version:"0.1",nodes:[{kind:"text",text:"hi " + input.name}]};',
  dependencies: [await dep('schema v1')], declaredInputs: ['name'], ...over,
});
const setup = async (opts = {}) => {
  const activation = new UserActivation(opts.activation);
  const trust = await TrustStore.create({ activation, ...opts.store });
  return { activation, trust, grant: (s) => trust.grant(s, RUNTIME, activation.mint({ purpose: 'trust-script', target: s.id })) };
};

test('scripts are untrusted by default, whatever their origin', async () => {
  const { trust } = await setup();
  for (const id of ['doc-1#calc', 'imported/doc#calc', 'synced/doc#calc']) {
    assert.deepEqual((await trust.check(await script({ id }), RUNTIME)).trusted, false);
  }
});

test('trust needs a fresh host activation for exactly that script', async () => {
  let clock = 0;
  const { activation, trust } = await setup({ activation: { now: () => clock, ttlMs: 1000 } });
  const s = await script();
  for (const token of [undefined, null, 'trust-script', {}, Object.freeze(Object.create(null)), JSON.parse(JSON.stringify(activation.mint({ purpose: 'trust-script', target: s.id })))]) {
    assert.equal((await trust.grant(s, RUNTIME, token)).granted, false);
  }
  assert.equal((await trust.grant(s, RUNTIME, activation.mint({ purpose: 'run-script', target: s.id }))).granted, false);
  assert.equal((await trust.grant(s, RUNTIME, activation.mint({ purpose: 'trust-script', target: 'other#calc' }))).granted, false);
  const expired = activation.mint({ purpose: 'trust-script', target: s.id });
  clock = 2000;
  assert.equal((await trust.grant(s, RUNTIME, expired)).granted, false);
  const token = activation.mint({ purpose: 'trust-script', target: s.id });
  assert.equal((await trust.grant(s, RUNTIME, token)).granted, true);
  assert.equal(activation.consume(token, { purpose: 'trust-script', target: s.id }), false, 'tokens are single use');
  assert.equal((await trust.check(s, RUNTIME)).trusted, true);
});

test('trust is bound to code, dependency digests, declared inputs, runtime and API', async () => {
  const { trust, grant } = await setup();
  const s = await script({ dependencies: [await dep('schema v1'), { id: 'snippet/a', digest: await sha256('a') }] });
  await grant(s);
  assert.equal((await trust.check(s, RUNTIME)).trusted, true);
  assert.equal((await trust.check({ ...s, dependencies: [...s.dependencies].reverse() }, RUNTIME)).trusted, true, 'order is canonical');
  const changed = [
    { ...s, source: s.source + ' ' },
    { ...s, dependencies: [await dep('schema v2'), s.dependencies[1]] },
    { ...s, dependencies: [s.dependencies[0]] },
    { ...s, dependencies: [...s.dependencies, { id: 'snippet/b', digest: await sha256('b') }] },
    { ...s, declaredInputs: ['name', 'secret'] },
  ];
  for (const c of changed) assert.deepEqual((await trust.check(c, RUNTIME)).reason, 'changed');
  assert.equal((await trust.check(s, { ...RUNTIME, version: '0.33.0' })).reason, 'changed');
  assert.equal((await trust.check({ ...s, id: 'doc-2#calc' }, RUNTIME)).reason, 'never-trusted');
  assert.notEqual(await scriptDigest(s, RUNTIME), await scriptDigest({ ...s, source: s.source.replace('hi', 'hı') }, RUNTIME));
});

test('a document cannot declare itself trusted', async () => {
  const { trust } = await setup();
  const s = await script();
  for (const claim of [{ ...s, trusted: true }, { ...s, trust: { digest: await scriptDigest(s, RUNTIME) } }, { ...s, executionPermission: 'granted' }]) {
    assert.equal((await trust.check(claim, RUNTIME)).trusted, false);
    assert.equal((await trust.check(claim, RUNTIME)).reason, 'invalid-script');
  }
  assert.equal((await trust.check({ ...s, dependencies: [{ id: 'x', digest: 'trusted' }] }, RUNTIME)).reason, 'invalid-script');
});

test('trust records never synchronize as execution permission', async () => {
  const shared = new MemoryTrustStorage();
  const deviceKey = await TrustStore.generateDeviceKey();
  const a = await setup({ store: { storage: shared, deviceKey } });
  const s = await script();
  await a.grant(s);
  assert.equal(shared.read().length, 1);
  // The same device restarting with its own key keeps its local grant.
  assert.equal((await (await TrustStore.create({ activation: new UserActivation(), storage: shared, deviceKey })).check(s, RUNTIME)).trusted, true);
  // The same records synced or copied to another device are not permission there.
  const other = await TrustStore.create({ activation: new UserActivation(), storage: shared });
  assert.equal((await other.check(s, RUNTIME)).reason, 'never-trusted');
  // A forged record for changed code, reusing a valid MAC, is dropped on load.
  const changed = { ...s, source: 'return evil;' };
  const forged = new MemoryTrustStorage();
  forged.write([{ ...shared.read()[0], digest: await scriptDigest(changed, RUNTIME) }, { schema: 'markright.trust/0.1', id: s.id, digest: await scriptDigest(s, RUNTIME), mac: '0'.repeat(64) }, { trusted: true }, null]);
  const loaded = await TrustStore.create({ activation: new UserActivation(), storage: forged, deviceKey });
  assert.equal((await loaded.check(changed, RUNTIME)).trusted, false);
  assert.equal((await loaded.check(s, RUNTIME)).trusted, false);
  // There is no sync export of trust: the store's public surface is local only.
  assert.deepEqual(Object.getOwnPropertyNames(TrustStore.prototype).sort(), ['check', 'constructor', 'grant', 'revoke']);
  await assert.rejects(() => TrustStore.create({ activation: new UserActivation(), deviceKey: { type: 'secret' } }));
  assert.throws(() => new TrustStore());
});

class RecordingHost {
  calls = [];
  runtime = RUNTIME;
  run(request) { this.calls.push(request); return { result: Promise.resolve({ status: 'ok', output: '{"version":"0.1","nodes":[]}', timings: {} }), cancel() {} }; }
}

test('opening, importing, syncing and other passive triggers never run a script', async () => {
  const { activation, trust, grant } = await setup();
  const host = new RecordingHost();
  const gate = new ExecutionGate({ trustStore: trust, host, activation });
  const s = await script();
  await grant(s);
  for (const trigger of [...NEVER_RUN_TRIGGERS, undefined, 'USER-RUN', 'user-run ']) {
    const r = await gate.run(s, { trigger, activation: activation.mint({ purpose: 'run-script', target: s.id }) });
    assert.equal(r.status, 'disabled', String(trigger));
  }
  assert.equal(host.calls.length, 0);
});

test('imported or remotely changed scripts stay disabled until trusted again', async () => {
  const { activation, trust, grant } = await setup();
  const host = new RecordingHost();
  const gate = new ExecutionGate({ trustStore: trust, host, activation });
  const runToken = (s) => activation.mint({ purpose: 'run-script', target: s.id });
  const imported = await script({ id: 'imported/doc#calc' });
  assert.equal((await gate.run(imported, { trigger: 'user-run', activation: runToken(imported) })).reason, 'never-trusted');
  const local = await script();
  await grant(local);
  assert.equal((await gate.run(local, { trigger: 'user-run', activation: runToken(local) })).status, 'ran');
  assert.equal((await gate.run(local, { trigger: 'user-run' })).reason, 'no-user-activation');
  const remote = { ...local, source: local.source.replace('hi', 'pwned') };
  assert.equal((await gate.run(remote, { trigger: 'user-run', activation: runToken(remote) })).reason, 'changed');
  const remoteDep = { ...local, dependencies: [await dep('schema v1 (remote edit)')] };
  assert.equal((await gate.run(remoteDep, { trigger: 'user-run', activation: runToken(remoteDep) })).reason, 'changed');
  assert.equal(host.calls.length, 1);
  await grant(remote);
  assert.equal((await gate.run(remote, { trigger: 'user-run', activation: runToken(remote) })).status, 'ran');
  assert.equal((await gate.run(local, { trigger: 'user-run', activation: runToken(local) })).reason, 'changed', 're-trusting new code revokes the old digest');
  await trust.revoke(remote.id);
  assert.equal((await gate.run(remote, { trigger: 'user-run', activation: runToken(remote) })).reason, 'never-trusted');
});

test('end to end: a trusted script runs in the real sandbox and returns sanitized output', { timeout: 15000 }, async () => {
  const { activation, trust, grant } = await setup();
  const gate = new ExecutionGate({ trustStore: trust, host: new SandboxHost(), activation });
  const s = await script();
  await grant(s);
  const r = await gate.run(s, { trigger: 'user-run', activation: activation.mint({ purpose: 'run-script', target: s.id }), inputs: { name: '<b>Ada</b>' } });
  assert.equal(r.status, 'ran');
  assert.deepEqual(r.output.nodes, [{ kind: 'text', text: 'hi <b>Ada</b>' }]);
  assert.ok(Object.isFrozen(r.output) && Object.isFrozen(r.output.nodes[0]));
  const bad = { ...s, id: 'doc-1#bad', source: 'return {version:"0.1",nodes:[{kind:"html",html:"<script>x()</script>"}]};' };
  await grant(bad);
  const rejected = await gate.run(bad, { trigger: 'user-run', activation: activation.mint({ purpose: 'run-script', target: bad.id }) });
  assert.deepEqual([rejected.status, rejected.outcome.status], ['failed', 'output-rejected']);
  const loop = { ...s, id: 'doc-1#loop', source: 'while(true){}' };
  await grant(loop);
  const stopped = await gate.run(loop, { trigger: 'user-run', activation: activation.mint({ purpose: 'run-script', target: loop.id }) });
  assert.deepEqual([stopped.status, stopped.outcome.code], ['failed', 'interrupted']);
});
