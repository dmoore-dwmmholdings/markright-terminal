# Sync security: threat model, keys and service protection (MRK-31)

Status: candidate for security review. Requirement MRK-R19 (Disegno MRK v4). Builds on ADR 0004 and ADR 0006.
Nothing here is deployed or provisioned. The rules run only against local `demo-` emulators. Production setup stays behind MRK-29 and its owner decisions.

## 1. Scope

Opt-in sync of selected collections (MRK-R17) to Firebase: Authentication, Firestore for metadata and conditional heads, Cloud Storage for encrypted blobs. Local authoring never needs an account.

Deliverables in this change:

| Part | File | Evidence |
| :- | :- | :- |
| Firestore rules | `service/firebase/firestore.rules` | `service/firebase/rules.emulator.mjs` |
| Storage rules | `service/firebase/storage.rules` | same, Storage emulator |
| Envelope v1, recovery wrap, rollback guard | `src/sync-crypto.mjs` | `test/sync-crypto.test.mjs`, `fixtures/sync/envelope-v1-vectors.json` |
| Limits, rate, backoff, chunk plan | `src/sync-limits.mjs` | `test/sync-service.test.mjs` |
| Content-free logs | `src/sync-log.mjs` | `test/sync-service.test.mjs` |
| Resumable outbox state machine | `src/sync-upload.mjs` | `test/sync-service.test.mjs` |

## 2. Assets and actors

Assets: document source, assets, paths and titles (all inside encrypted manifests), collection epoch keys, recovery secrets, device credentials, the user's quota and bill.

| Actor | Can | Must not be able to |
| :- | :- | :- |
| Another signed-in user | Use their own tenant | Read, list or write any other tenant path (Firestore or Storage) |
| Holder of a stolen ID token without an enrolled device claim | Ask to enroll a new device | Read or write synced data |
| Revoked device | Keep what it already copied | Read or write anything after revocation; receive new epoch keys |
| Enrolled, compromised device | Read collections it holds keys for | Forge completion records, change quotas, activate devices |
| Firebase service, insider or misconfigured rules | See metadata and ciphertext; deny service; replay old heads | Read plaintext; swap ciphertext between documents/revisions undetected; roll a device back silently |
| Network attacker | Observe TLS metadata | Anything beyond that (TLS is the platform's) |
| Abusive or buggy client | Spend its own quota | Exceed hard size caps or the tenant quota; write after suspension |

## 3. Authorization model (rules)

- Every path is `tenants/{uid}/...`. `request.auth.uid` must equal the tenant id.
- Every data read and write also needs an active device. The device id is a custom token claim `device`, minted by the trusted enrollment service. `tenants/{uid}/devices/{device}.status` must be `active`. A copied claim from another user does not match, because the device record lives under the tenant.
- Trusted records are server-only (client `write: if false`): `devices`, `service/quota`, `epochs`, `verifiedBlobs`, Storage `blobs/`.
- Revisions are immutable (identical retry only). Heads move only by compare-and-set from the current head to a revision whose parent is that head and whose blob is verified. Nothing is deletable by a client.
- Revisions must name a `current` key epoch. After a revocation the rotation service retires the old epoch, so future revisions use the new key.
- Wrapped epoch keys (`keyEnvelopes/{device}.{epoch}`) are readable only by the device they were wrapped for, only once that device is active. They can be written for a pending enrollment or an active device, never a revoked, unknown or own device, and `approvedBy` must be the writer's own device.
- Storage staging objects are create-only, unreadable by clients, `application/octet-stream`, with exactly the custom metadata `digest` (64 hex) and `device` (the caller's device). Finalized blobs are server-written and readable with `get` only (no listing).

## 4. Encryption

Envelope v1 (`src/sync-crypto.mjs`) uses only the platform Web Crypto: AES-256-GCM with 128-bit tags, HKDF-SHA-256 and SHA-256. Each blob gets a fresh random 256-bit salt and 96-bit nonce from the OS CSPRNG. Its key is derived from the epoch key with HKDF over the canonical context.

- Associated data is a canonical, length-prefixed encoding of tenant, collection, document, revision, role, parent ids, format profile, epoch and suite. A server that returns a valid envelope for a different document, revision, parent set or tenant fails authentication.
- The parser accepts exactly one layout: magic, version, suite, epoch id, salt, nonce, ciphertext length, ciphertext and tag. Unknown versions or suites, truncation, trailing bytes and oversize lengths fail closed.
- The storage digest is SHA-256 of the whole envelope, never of plaintext. Equal plaintexts give unrelated digests, so there is no plaintext deduplication.
- An all-zero or wrong-length random value is treated as a randomness failure.
- `checkHeadAdvance` reports a head that does not descend from the last head this device saw (`rollback-or-divergence`) instead of accepting it.
- Vectors: `fixtures/sync/envelope-v1-vectors.json`. The test rebuilds them a second way with `node:crypto` and checks HKDF against RFC 5869 case 1. Swift (CryptoKit), Windows and Linux clients must reproduce the same vectors before beta.

Not implemented yet: device-to-device key wrapping. ADR 0004 names HPKE (RFC 9180). There is no audited HPKE in the Node, Swift and Rust toolchains we have pinned yet, and building it from parts would be new cryptography. This waits on a library choice (see section 10).

## 5. Metadata the service can see

The service sees, and this design does not hide: account id and sign-in provider; collection, document, revision and epoch ids (random, not names); the revision graph (parents, tombstones); ciphertext sizes and upload times; envelope digests; device ids, enrollment times and public keys; quota usage; request timing and IP addresses. Paths, titles, source, attachments and computed values stay inside encrypted manifests. Padding sizes to buckets is a possible later step; it costs storage.

## 6. Keys, enrollment and recovery

- Each collection epoch has a random 256-bit key, kept only in OS-protected storage (Keychain, DPAPI/Credential Manager, Secret Service) and in wrapped envelopes. Never in documents, synced fields or logs.
- Recovery (recommended in ADR 0004): a high-entropy 256-bit recovery secret, shown once for user custody and checked before the app claims recovery works. `wrapEpochKey` wraps epoch keys under it with HKDF domain separation and the tenant, collection and epoch as associated data. A human password is never used as a key. Password reset does not recover content.
- Loss of every device and the recovery secret means the encrypted cloud copy is unrecoverable. Local files on any device stay readable.
- Enrollment: the new device signs in, receives a pending device id, writes `enrollments/{device}` (public key, challenge, server time). A trusted device shows the fingerprint, the user confirms, the trusted device writes the wrapped key, and the trusted service activates the device. The server cannot activate a device by itself without a key holder's wrap, and a pending device cannot read anything.

## 7. Sign-out, device removal and account deletion

| Event | Server | This device | Other devices |
| :- | :- | :- | :- |
| Sign-out (proposed default) | Trusted service revokes the device record. If offline, revocation happens at next contact or from another device. | Stops sync. Deletes its device credential and epoch keys from OS storage. Keeps local documents and the outbox for export. | Unchanged. |
| Device removal from another device | Device record set to `revoked`; reads and writes fail on the next request (tested). Rotation service creates a new epoch and retires the old one. | Its pending uploads are rejected and kept locally for export. It keeps any plaintext and old keys it already had: rotation cannot erase them. | A remaining device rewraps the new epoch for each remaining active device (tested). |
| Account deletion | Trusted purge: suspend the quota record, revoke all devices, delete the Firestore tenant tree, the Storage tenant prefix and the Auth user. Retention of provider backups is part of the MRK-29 retention decision. | Local files remain. Keys for the deleted account are removed. | Same as this device on next contact. |

Re-encrypting old history after a revocation is a separate, costly migration. It is not automatic.

## 8. Cost, size, rate and abuse controls

| Control | Value | Enforced by | Test |
| :- | :- | :- | :- |
| Hard envelope cap | 32 MiB | `storage.rules`, `checkUpload`, `createOperation` | limits match rules; size tests |
| Per-object cap | `quota.maxObjectBytes` | `storage.rules` | emulator: 1 MiB + 1 byte denied |
| Tenant storage quota | `bytesUsed + size <= bytesLimit` | `storage.rules` (finalizer updates `bytesUsed`) | emulator: over quota denied |
| Suspension switch | `quota.suspended` | both rules files; reads stay allowed so the user can get data out | emulator: suspended writes denied |
| Id and field bounds | ids 1-128 `[A-Za-z0-9_-]`, key envelope 16-2048 chars, enrollment key 43 chars | rules | emulator: malformed denied |
| Content type and metadata allowlist | octet-stream; `digest`, `device` only | `storage.rules` | emulator |
| Client upload rate | 30 per minute | `TokenBucket` | unit |
| Client metadata writes | 120 per minute | `TokenBucket` | unit |
| Retries | at most 8 attempts, full-jitter exponential backoff from 500 ms to 5 min, then pause for the user | `backoffDelay`, outbox `paused` | unit |
| Resumable uploads | 8 MiB chunks (multiple of 256 KiB); resume from the confirmed offset, restart the same bytes if the session is lost; never re-encrypt | `chunkPlan`, `sync-upload.mjs` | unit; emulator pause/resume of a 768 KiB upload |

Rules cannot count requests. Server-side rate limits need Firebase App Check, the Auth abuse limits and quota alerts in the real project. These are MRK-29 provisioning items.

## 9. Logs

`createSyncLogger` accepts only listed events and fields (`op`, `phase`, `code`, `attempt`, `durationMs`, `bytes`). Unknown fields are dropped and counted. Strings must look like ids. Error messages are never copied, only their code. Byte counts are rounded up to a power of two. The test feeds document text, a path and key material and checks none of it is in the output. Do not upload user documents for diagnostics.

## 10. Open gates before encrypted sync beta

1. Independent security review of the rules, envelope v1 and this document.
2. HPKE (or another audited key-wrapping scheme) library choice for Swift, Rust/Tauri and Node, with shared vectors.
3. Recovery UX and custody (owner decision, ADR 0004): user-held secret recommended.
4. Sign-out default: forget keys (recommended, stated above) or keep them.
5. Trusted services (enrollment and custom claims, finalizer, rotation, purge) are specified here and not built. The finalizer must pin the Storage object generation and re-check digest and length.
6. Emulator gap: firebase-tools 15.35.0 evaluates every Storage upload as `create`, so overwrite denial (`update: if false`) cannot be shown in the emulator. Production rules deny it. The finalizer generation pin covers it either way.
7. Production project, region, budget cap, auth providers, App Check and retention (MRK-29, owner decisions). Never deploy these rules before that.

## 11. How to run

```
npm test                                   # unit tests, no network
export FIREBASE_EMULATORS_PATH=<private dir, never ~/.cache/firebase>
service/firebase/run-emulator-tests.sh     # loopback ports 9460-9465, demo project only
```
