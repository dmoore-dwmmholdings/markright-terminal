# Sandbox and trust boundary (MRK-23, Disegno MRK-R11)

Status: implemented in `src/sandbox/`, adversarial tests in `test/sandbox-*.test.mjs`.
The runtime is fixed by ADR 0006 decision 4: desktop QuickJS
(quickjs-emscripten 0.32.0) in a killable worker. iOS scripts stay inert.

## Parts

| Module | Job |
| :- | :- |
| `protocol.mjs` | Wire protocol 1, limits, exact-key frame validation in both directions. |
| `runtime-interface.mjs` | `defineRuntimeAdapter`: the plug-in point for the MRK-22 language profile. |
| `quickjs-runtime.mjs` | Default adapter. Memory, stack and interrupt limits; no Date, Proxy or TypedArrays; eval and Function removed. |
| `worker.mjs` | Worker entry. One run per worker. Empty env, argv and execArgv. |
| `host.mjs` | `SandboxHost`. Starts a fresh worker per run, enforces the wall clock by `terminate()`, never rejects. |
| `activation.mjs` | `UserActivation`. Unforgeable single-use tokens bound to a purpose and a target, 5 s expiry. |
| `trust.mjs` | `TrustStore`. Local trust bound to a SHA-256 digest of code, dependencies, declared inputs and runtime. Records are HMAC'd with a non-extractable device key. |
| `output.mjs` | Strict JSON output schema 0.1, inert HTML renderer, `OutputActionBroker`. |
| `gate.mjs` | `ExecutionGate`. Only an explicit `user-run` trigger with a run-script activation runs a trusted script. |

## Limits (defaults, hard maximums)

CPU 100 ms (2 s), wall 1 s (5 s), guest heap 8 MiB (32 MiB), guest stack
256 KiB (1 MiB), source, input and output 64 KiB (256 KiB). The worker's V8
heap is capped by `resourceLimits` (48 MB old generation).

## What the tests show

- Infinite loops are interrupted; a loop that ignores the interrupt is killed
  at the wall limit; the editor event loop keeps ticking during a run.
- Guest heap exhaustion, V8 heap exhaustion in the worker, recursion and
  native host-stack overflow (deeply nested `JSON.stringify`) end the run
  and leave the host working.
- Prototype abuse, malformed host and worker frames, and credential probes
  (env sentinel) do not cross the boundary.
- Opening, importing, syncing, remote change, render, preview, export and
  background triggers never run a script. Any change to code, a dependency
  digest, declared inputs or the runtime invalidates trust. Trust records
  copied to another device are not execution permission there.
- Output cannot carry HTML, links, images or native calls. Actions are only
  https navigation and clipboard write, and each needs a host-minted
  activation and a confirm step. No path reads the clipboard.

## Open gates (not shown)

- OS process sandbox and network isolation. The worker is a thread in the
  editor process; it has no ambient network API, but that is not an OS
  boundary.
- Tauri webview workers (WebView2, WebKitGTK, WKWebView) and the renderer CSP.
- WKWebView navigation delegate is not a network boundary; some native loader
  APIs are outside the MRK-9 coverage.
- Device key persistence in the Keychain or OS credential store. An
  in-memory key loses trust on restart, which fails safe.
- Wiring activation tokens to real native or trusted UI gestures.
- iOS execution stays inert (MRK-28, App Review).
- The MRK-22 language profile. Removing eval is hardening, not the profile.
- Independent security review.
- `quickjs-emscripten` and `jsonc-parser` are devDependencies but are
  imported from `src/`; move them to dependencies when the desktop bundle
  ships the sandbox.
