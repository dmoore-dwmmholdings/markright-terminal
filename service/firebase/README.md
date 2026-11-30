# Markright sync rules (MRK-31)

Firestore and Cloud Storage security rules for opt-in sync (Disegno MRK-R19). Emulator only: there is no Firebase project and these rules are never deployed before the MRK-29 provisioning gate.

Design, threat model, limits and open gates: `docs/sync-threat-model.md`.

## Run

```
export FIREBASE_EMULATORS_PATH=<private directory>   # never ~/.cache/firebase
./run-emulator-tests.sh
```

- Project `demo-markright-mrk31` (a `demo-` project cannot reach real services).
- Loopback ports 9460 Firestore, 9461 Storage, 9462 hub, 9463 logging. UI off.
- The test file refuses to run unless both emulator hosts are exactly those ports. `emulators:exec` stops its emulators at the end.
- Expected `PERMISSION_DENIED` and `EvaluationException` lines in the log are negative-test evidence.

Tested with firebase-tools 15.35.0, Temurin 26.0.1, firebase 13.2.0 and @firebase/rules-unit-testing 6.0.0.

## Trusted records

`devices`, `service/quota`, `epochs`, `verifiedBlobs` and Storage `blobs/` are written only by trusted services (Admin SDK). The tests seed them with rules disabled. Those services are specified, not built.

## Known emulator gap

The Storage emulator evaluates every upload, including a replacement, as `create`. Production treats a replacement as `update`, which these rules deny. The finalizer must also pin the object generation and re-check digest and length.
