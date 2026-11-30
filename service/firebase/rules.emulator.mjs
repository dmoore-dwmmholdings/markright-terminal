// MRK-31 (MRK-R19.AC1, AC3): Firestore and Storage rules, emulator only.
// Run with ./run-emulator-tests.sh. Never point this at a real project.
import test, {after, beforeEach, describe} from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {initializeTestEnvironment, assertFails, assertSucceeds} from '@firebase/rules-unit-testing';
import {doc, setDoc, getDoc, getDocs, deleteDoc, updateDoc, collection, writeBatch, serverTimestamp} from 'firebase/firestore';

// Fail closed: refuse any endpoint but the dedicated loopback emulators.
assert.equal(process.env.FIRESTORE_EMULATOR_HOST, '127.0.0.1:9460');
assert.equal(process.env.FIREBASE_STORAGE_EMULATOR_HOST, '127.0.0.1:9461');
const PROJECT = 'demo-markright-mrk31';
assert.ok(PROJECT.startsWith('demo-'));

const read = name => fs.readFileSync(new URL(name, import.meta.url), 'utf8');
const env = await initializeTestEnvironment({
  projectId: PROJECT,
  firestore: {host: '127.0.0.1', port: 9460, rules: read('./firestore.rules')},
  storage: {host: '127.0.0.1', port: 9461, rules: read('./storage.rules')},
});
after(() => env.cleanup());

const MiB = 1024 * 1024;
const hex = n => n.toString(16).padStart(64, '0');
const D0 = hex(1), D1 = hex(2), D2 = hex(3), FORGED = hex(4);
const col = (t = 'alice', c = 'c') => `tenants/${t}/collections/${c}`;
const quota = (over = {}) => ({suspended: false, bytesLimit: 4 * MiB, bytesUsed: 0, maxObjectBytes: 1 * MiB, ...over});

async function admin(fn) { await env.withSecurityRulesDisabled(ctx => fn(ctx.firestore(), ctx.storage())); }
async function seed({aliceQuota = quota()} = {}) {
  await admin(async db => {
    await setDoc(doc(db, 'tenants/alice/devices/d1'), {status: 'active'});
    await setDoc(doc(db, 'tenants/alice/devices/d2'), {status: 'active'});
    await setDoc(doc(db, 'tenants/alice/devices/dold'), {status: 'revoked'});
    await setDoc(doc(db, 'tenants/alice/service/quota'), aliceQuota);
    await setDoc(doc(db, `${col()}/epochs/e1`), {status: 'current'});
    await setDoc(doc(db, `${col()}/epochs/e0`), {status: 'retired'});
    await setDoc(doc(db, `${col()}/verifiedBlobs/${D0}`), {complete: true});
    await setDoc(doc(db, 'tenants/bob/devices/b1'), {status: 'active'});
    await setDoc(doc(db, 'tenants/bob/service/quota'), quota());
    await setDoc(doc(db, `${col('bob')}/epochs/e1`), {status: 'current'});
  });
}
const ctx = (uid, device) => env.authenticatedContext(uid, device === undefined ? {} : {device});
const fsOf = (uid, device) => ctx(uid, device).firestore();
const alice = () => fsOf('alice', 'd1');
const rev = (parent = null, blob = D0, extra = {}) => ({document: 'doc', parent, blob, tombstone: false, epoch: 'e1', ...extra});
async function published(db = alice()) {
  await setDoc(doc(db, `${col()}/revisions/r0`), rev());
  await setDoc(doc(db, `${col()}/heads/doc`), {revision: 'r0'});
  return db;
}

beforeEach(async () => { await env.clearFirestore(); await env.clearStorage(); await seed(); });

describe('Firestore isolation', () => {
  test('an active owner device can publish and read a verified revision', async () => {
    const a = await published();
    assert.equal((await assertSucceeds(getDoc(doc(a, `${col()}/heads/doc`)))).data().revision, 'r0');
  });

  test('other users cannot read or write any tenant data, even with a copied device claim', async () => {
    await published();
    for (const intruder of [fsOf('bob', 'b1'), fsOf('bob', 'd1'), env.unauthenticatedContext().firestore()]) {
      for (const p of [`${col()}/heads/doc`, `${col()}/revisions/r0`, `${col()}/verifiedBlobs/${D0}`, `${col()}/epochs/e1`,
        'tenants/alice/devices/d1', 'tenants/alice/service/quota']) {
        await assertFails(getDoc(doc(intruder, p)));
      }
      await assertFails(getDocs(collection(intruder, `${col()}/revisions`)));
      await assertFails(setDoc(doc(intruder, `${col()}/revisions/x`), rev()));
      await assertFails(setDoc(doc(intruder, `${col()}/heads/doc`), {revision: 'r0'}));
      await assertFails(setDoc(doc(intruder, 'tenants/alice/enrollments/d1'), {publicKey: 'A'.repeat(43), challenge: 'c', createdAt: serverTimestamp()}));
    }
    // Bob's own active device still cannot point at alice's revision from his tenant.
    await assertFails(setDoc(doc(fsOf('bob', 'b1'), `${col('bob')}/heads/doc`), {revision: 'r0'}));
  });

  test('a revoked device, or a session without an enrolled device, is denied reads and writes', async () => {
    await published();
    for (const db of [fsOf('alice', 'dold'), fsOf('alice'), fsOf('alice', 'unknown'), fsOf('alice', '../d1')]) {
      await assertFails(getDoc(doc(db, `${col()}/heads/doc`)));
      await assertFails(getDoc(doc(db, `${col()}/revisions/r0`)));
      await assertFails(setDoc(doc(db, `${col()}/revisions/r1`), rev('r0')));
    }
  });

  test('device revocation takes effect on the next request', async () => {
    const a = await published();
    await admin(db => setDoc(doc(db, 'tenants/alice/devices/d1'), {status: 'revoked'}));
    await assertFails(getDoc(doc(a, `${col()}/heads/doc`)));
    await assertFails(setDoc(doc(a, `${col()}/revisions/r1`), rev('r0')));
  });

  test('a suspended tenant keeps read access but cannot write', async () => {
    const a = await published();
    await admin(db => updateDoc(doc(db, 'tenants/alice/service/quota'), {suspended: true}));
    await assertSucceeds(getDoc(doc(a, `${col()}/heads/doc`)));
    await assertFails(setDoc(doc(a, `${col()}/revisions/r1`), rev('r0')));
    await assertFails(setDoc(doc(a, `${col()}/heads/doc`), {revision: 'r0'}));
  });

  test('clients cannot write trusted records: devices, quota, epochs, completion', async () => {
    const a = alice();
    await assertFails(setDoc(doc(a, 'tenants/alice/devices/d1'), {status: 'active'}));
    await assertFails(setDoc(doc(a, 'tenants/alice/devices/dold'), {status: 'active'}));
    await assertFails(updateDoc(doc(a, 'tenants/alice/service/quota'), {bytesLimit: 1e12}));
    await assertFails(setDoc(doc(a, `${col()}/epochs/e9`), {status: 'current'}));
    await assertFails(setDoc(doc(a, `${col()}/epochs/e0`), {status: 'current'}));
    await assertFails(setDoc(doc(a, `${col()}/verifiedBlobs/${D1}`), {complete: true}));
    await assertFails(setDoc(doc(a, 'tenants/alice'), {x: 1}));
    await assertFails(setDoc(doc(a, 'other/root'), {x: 1}));
  });

  test('a retired key epoch, an unknown epoch or a non-digest blob id is rejected', async () => {
    const a = alice();
    await assertFails(setDoc(doc(a, `${col()}/revisions/r0`), rev(null, D0, {epoch: 'e0'})));
    await assertFails(setDoc(doc(a, `${col()}/revisions/r0`), rev(null, D0, {epoch: 'e7'})));
    await assertFails(setDoc(doc(a, `${col()}/revisions/r0`), rev(null, 'blob0')));
    await assertFails(setDoc(doc(a, `${col()}/revisions/r0`), rev(null, D0.toUpperCase().replace('0', 'G'))));
    await assertFails(setDoc(doc(a, `${col()}/revisions/r0`), rev(null, D0, {title: 'plaintext leak'})));
  });

  test('a head cannot publish an unverified blob or a forged completion batch', async () => {
    const a = await published();
    await setDoc(doc(a, `${col()}/revisions/r1`), rev('r0', D1));
    await assertFails(setDoc(doc(a, `${col()}/heads/doc`), {revision: 'r1'}));
    const batch = writeBatch(a);
    batch.set(doc(a, `${col()}/verifiedBlobs/${FORGED}`), {complete: true});
    batch.set(doc(a, `${col()}/revisions/r2`), rev('r0', FORGED));
    batch.set(doc(a, `${col()}/heads/doc`), {revision: 'r2'});
    await assertFails(batch.commit());
    assert.equal((await getDoc(doc(a, `${col()}/heads/doc`))).data().revision, 'r0');
    assert.equal((await getDoc(doc(a, `${col()}/revisions/r2`))).exists(), false);
  });

  test('revisions are immutable, identical retries succeed and nothing is deletable', async () => {
    const a = await published();
    await assertSucceeds(setDoc(doc(a, `${col()}/revisions/r0`), rev()));
    await assertFails(setDoc(doc(a, `${col()}/revisions/r0`), rev(null, D1)));
    await assertFails(deleteDoc(doc(a, `${col()}/revisions/r0`)));
    await assertFails(deleteDoc(doc(a, `${col()}/heads/doc`)));
  });

  test('concurrent sibling heads keep one winner and both candidates', async () => {
    const a = await published();
    await admin(db => setDoc(doc(db, `${col()}/verifiedBlobs/${D1}`), {complete: true}));
    await setDoc(doc(a, `${col()}/revisions/x`), rev('r0', D1));
    await setDoc(doc(a, `${col()}/revisions/y`), rev('r0', D1));
    const outcomes = await Promise.allSettled(['x', 'y'].map(r => setDoc(doc(a, `${col()}/heads/doc`), {revision: r})));
    assert.equal(outcomes.filter(o => o.status === 'fulfilled').length, 1);
    for (const id of ['x', 'y']) assert.ok((await getDoc(doc(a, `${col()}/revisions/${id}`))).exists());
  });
});

describe('Enrollment and wrapped keys', () => {
  const enrollment = () => ({publicKey: 'Q'.repeat(43), challenge: 'ch1', createdAt: serverTimestamp()});

  test('a pending device can request enrollment and see only its own request', async () => {
    const pending = fsOf('alice', 'dnew');
    await assertSucceeds(setDoc(doc(pending, 'tenants/alice/enrollments/dnew'), enrollment()));
    await assertSucceeds(getDoc(doc(pending, 'tenants/alice/enrollments/dnew')));
    await assertFails(getDoc(doc(pending, `${col()}/heads/doc`)));
    await assertFails(getDocs(collection(pending, 'tenants/alice/enrollments')));
    await assertFails(setDoc(doc(pending, 'tenants/alice/enrollments/dnew'), enrollment()));
    await assertFails(deleteDoc(doc(pending, 'tenants/alice/enrollments/dnew')));
  });

  test('enrollment requests are bounded, self-addressed and cannot revive a revoked device', async () => {
    const pending = fsOf('alice', 'dnew');
    await assertFails(setDoc(doc(pending, 'tenants/alice/enrollments/other'), enrollment()));
    await assertFails(setDoc(doc(pending, 'tenants/alice/enrollments/dnew'), {...enrollment(), createdAt: new Date(0)}));
    await assertFails(setDoc(doc(pending, 'tenants/alice/enrollments/dnew'), {...enrollment(), publicKey: 'x'.repeat(4000)}));
    await assertFails(setDoc(doc(pending, 'tenants/alice/enrollments/dnew'), {...enrollment(), note: 'extra'}));
    await assertFails(setDoc(doc(fsOf('alice', 'dold'), 'tenants/alice/enrollments/dold'), enrollment()));
    await assertFails(setDoc(doc(fsOf('alice'), 'tenants/alice/enrollments/dnew'), enrollment()));
  });

  test('a trusted device wraps a key for a pending device, which reads it only once active', async () => {
    await setDoc(doc(fsOf('alice', 'dnew'), 'tenants/alice/enrollments/dnew'), enrollment());
    const envelope = {device: 'dnew', epoch: 'e1', envelope: 'A'.repeat(120), approvedBy: 'd1'};
    await assertSucceeds(setDoc(doc(alice(), `${col()}/keyEnvelopes/dnew.e1`), envelope));
    await assertFails(getDoc(doc(fsOf('alice', 'dnew'), `${col()}/keyEnvelopes/dnew.e1`)));
    await admin(db => setDoc(doc(db, 'tenants/alice/devices/dnew'), {status: 'active'}));
    await assertSucceeds(getDoc(doc(fsOf('alice', 'dnew'), `${col()}/keyEnvelopes/dnew.e1`)));
    // Another active device of the same user cannot read a key wrapped for someone else.
    await assertFails(getDoc(doc(fsOf('alice', 'd2'), `${col()}/keyEnvelopes/dnew.e1`)));
    await assertFails(getDocs(collection(alice(), `${col()}/keyEnvelopes`)));
    await assertFails(setDoc(doc(alice(), `${col()}/keyEnvelopes/dnew.e1`), {...envelope, envelope: 'B'.repeat(120)}));
  });

  test('keys cannot be wrapped for revoked, unknown or own devices, retired epochs or forged approvers', async () => {
    await setDoc(doc(fsOf('alice', 'dnew'), 'tenants/alice/enrollments/dnew'), enrollment());
    const a = alice(), base = {epoch: 'e1', envelope: 'A'.repeat(120), approvedBy: 'd1'};
    await assertFails(setDoc(doc(a, `${col()}/keyEnvelopes/dold.e1`), {...base, device: 'dold'}));
    await assertFails(setDoc(doc(a, `${col()}/keyEnvelopes/ghost.e1`), {...base, device: 'ghost'}));
    await assertFails(setDoc(doc(a, `${col()}/keyEnvelopes/d1.e1`), {...base, device: 'd1'}));
    await assertFails(setDoc(doc(a, `${col()}/keyEnvelopes/dnew.e0`), {...base, device: 'dnew', epoch: 'e0'}));
    await assertFails(setDoc(doc(a, `${col()}/keyEnvelopes/dnew.e1`), {...base, device: 'dnew', approvedBy: 'd2'}));
    await assertFails(setDoc(doc(a, `${col()}/keyEnvelopes/wrong-id`), {...base, device: 'dnew'}));
    await assertFails(setDoc(doc(fsOf('alice', 'dnew'), `${col()}/keyEnvelopes/dnew.e1`), {...base, device: 'dnew', approvedBy: 'dnew'}));
    // Rotation: an active device may rewrap a new epoch for a remaining active device.
    await assertSucceeds(setDoc(doc(a, `${col()}/keyEnvelopes/d2.e1`), {...base, device: 'd2'}));
  });
});

describe('Storage blobs', () => {
  const storageOf = (uid, device) => ctx(uid, device).storage();
  const meta = (over = {}) => ({contentType: 'application/octet-stream', customMetadata: {digest: D1, device: 'd1', ...over}});
  const bytes = n => new Uint8Array(n).fill(7);
  const put = (st, path, data = bytes(64), m = meta()) => st.ref(path).put(data, m).then(s => s);
  const staging = (op = 'op1', t = 'alice') => `${col(t)}/staging/${op}`;

  test('an active owner device can stage an encrypted envelope', async () => {
    await assertSucceeds(put(storageOf('alice', 'd1'), staging()));
  });

  test('other users, revoked devices and anonymous sessions cannot stage or read', async () => {
    await admin((db, st) => st.ref(`${col()}/blobs/${D0}`).put(bytes(32), {contentType: 'application/octet-stream'}).then(s => s));
    for (const st of [storageOf('bob', 'b1'), storageOf('bob', 'd1'), storageOf('alice', 'dold'), storageOf('alice'), env.unauthenticatedContext().storage()]) {
      await assertFails(put(st, staging(), bytes(64), meta({device: 'b1'})));
      await assertFails(put(st, staging()));
      await assertFails(st.ref(`${col()}/blobs/${D0}`).getMetadata());
    }
    await assertSucceeds(storageOf('alice', 'd1').ref(`${col()}/blobs/${D0}`).getMetadata());
    await assertFails(storageOf('alice', 'd1').ref(`${col()}/blobs`).listAll());
  });

  test('staged objects are write-once and unreadable by clients; blobs are server-written', async () => {
    const st = storageOf('alice', 'd1');
    await put(st, staging());
    // Emulator gap (firebase-tools 15.35.0): every upload, including a replacement, is evaluated
    // as `create`, so production overwrite denial (`update: if false`) cannot be shown here. The finalizer pins the object generation and digest (see README).
    await assertFails(st.ref(staging()).getMetadata());
    await assertFails(st.ref(staging()).updateMetadata({customMetadata: {digest: D2}}));
    await assertFails(st.ref(staging()).delete());
    await assertFails(put(st, `${col()}/blobs/${D1}`));
    await assertFails(put(st, `tenants/alice/elsewhere/${D1}`));
  });

  test('size, quota, suspension, content type and metadata limits are enforced', async () => {
    const st = storageOf('alice', 'd1');
    await assertFails(put(st, staging('big'), bytes(1 * MiB + 1)));
    await assertFails(put(st, staging('empty'), bytes(0)));
    await assertFails(put(st, staging('type'), bytes(64), {...meta(), contentType: 'text/markdown'}));
    await assertFails(put(st, staging('extra'), bytes(64), {...meta(), customMetadata: {digest: D1, device: 'd1', title: 'leak'}}));
    await assertFails(put(st, staging('digest'), bytes(64), meta({digest: 'not-a-digest'})));
    await assertFails(put(st, staging('device'), bytes(64), meta({device: 'd2'})));
    await assertFails(put(st, staging('../escape'), bytes(64)));
    await admin(db => updateDoc(doc(db, 'tenants/alice/service/quota'), {bytesUsed: 4 * MiB - 10}));
    await assertFails(put(st, staging('quota'), bytes(64)));
    await admin(db => updateDoc(doc(db, 'tenants/alice/service/quota'), {bytesUsed: 0, suspended: true}));
    await assertFails(put(st, staging('suspended'), bytes(64)));
  });

  test('a resumable upload can pause and resume, and stays within the object limit', async () => {
    const st = storageOf('alice', 'd1');
    const task = st.ref(staging('resumable')).put(bytes(768 * 1024), meta());
    let paused = false;
    await new Promise((resolve, reject) => task.on('state_changed', snap => {
      if (!paused && snap.bytesTransferred > 0 && snap.bytesTransferred < snap.totalBytes) { paused = true; task.pause(); setTimeout(() => task.resume(), 50); }
    }, reject, resolve));
    assert.equal(task.snapshot.bytesTransferred, 768 * 1024);
    await assertFails(st.ref(staging('resumable-big')).put(bytes(2 * MiB), meta()).then(s => s));
  });
});
