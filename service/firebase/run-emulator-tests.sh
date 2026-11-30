#!/usr/bin/env bash
# MRK-31: run the rules tests against loopback demo emulators only.
# Ports 9460-9465 (see firebase.json). The exec command stops its own emulators.
set -euo pipefail
cd "$(dirname "$0")"
: "${FIREBASE_EMULATORS_PATH:?set a private FIREBASE_EMULATORS_PATH; never use ~/.cache/firebase}"
case "$FIREBASE_EMULATORS_PATH" in
  *"/.cache/firebase"*) echo "refusing the shared ~/.cache/firebase emulator cache" >&2; exit 2 ;;
esac
export FIREBASE_EMULATORS_PATH
exec firebase emulators:exec --project demo-markright-mrk31 --only firestore,storage \
  --config firebase.json 'node --test --test-reporter=spec rules.emulator.mjs'
