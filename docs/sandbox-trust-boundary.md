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
| `process-host.mjs` | `ProcessSandboxHost` (MRK-60). Same contract as `SandboxHost`, but each run is a fresh OS process under Seatbelt and the Node permission model. SIGKILL at the wall limit. |
| `process-child.mjs` | Child entry. Reads one execute frame on stdin, writes frames on fd 3; stdout and stderr are discarded. |
| `os-sandbox.mjs` | Builds the deny-by-default macOS Seatbelt profile; fails closed on other platforms or unsafe paths. |
| `device-key.mjs` | `MacKeychainDeviceKeyStore` (MRK-60): the trust HMAC key persists in the macOS Keychain and loads as a non-extractable key. `MemoryDeviceKeyStore` for tests. |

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

## Process and network isolation (MRK-60)

`ProcessSandboxHost` runs every execution in a new process:

    sandbox-exec -p <profile> node --permission --allow-fs-read=<runtime paths>
      --max-old-space-size=48 --disable-proto=throw process-child.mjs <adapter>

The Seatbelt profile is `(deny default)`. It allows exec and read of the one
Node binary, reads of the system libraries and the runtime's own read-only
paths (`src/sandbox`, the adapter's folder, the QuickJS packages), metadata of
those paths' ancestors, sysctl reads and a listing of `/`. Everything else is
denied by the kernel: all network (TCP, UDP, Unix sockets, DNS, listen), file
writes, fork and exec, Mach lookups and IOKit. The environment is empty.

Route choice. Apple's supported route for a shipped Mac app is an embedded XPC
service or helper signed with `com.apple.security.app-sandbox` and without the
`network.client` and `network.server` entitlements. It needs a signed bundle
and a native runtime inside the service, and the desktop host today is an
unsigned Node process (the Tauri sidecar model). `sandbox-exec` applies the
same kernel Seatbelt engine to that process now. It is deprecated in its man
page and SBPL is not a public API, so the host fails closed: on another
platform, without `/usr/bin/sandbox-exec`, or when a path cannot be quoted
safely, `run()` returns `rejected / os-sandbox-unavailable` and starts nothing.
Moving the Mac app to an App Sandbox XPC service is a ship decision (see open
gates).

The Node permission model is a second layer for files, child processes,
workers and addons. It does not cover network in Node 24, which the control
test shows: without Seatbelt, the same escaped-guest probes connect.

Evidence: `test/sandbox-process.test.mjs`. A fixture adapter acts as a guest
that has escaped QuickJS into Node, and tries loopback TCP, a Unix socket,
UDP, fetch, DNS, listen, reading a credential sentinel, writing a file and
spawning `/bin/echo`. All are blocked with both layers and with Seatbelt alone
(EPERM); the listeners see zero connections. The QuickJS quotas, wall-clock
kill, event-loop responsiveness, crash, V8 OOM, malformed, oversized and
extra-key frames, stdout noise, cancel and the concurrency quota are covered.
Process start costs about 60-80 ms per run on an M-series Mac under load.

## Device key in the Keychain (MRK-60)

`TrustStore.create({ deviceKeyStore: new MacKeychainDeviceKeyStore() })` loads
the HMAC key from a generic-password item (service
`com.dwmm.markright.trust-device-key`, account `trust-store-v1`) in the login
keychain, or creates 32 random bytes there on first use. The key is imported
as non-extractable. The item is a file-keychain item, which iCloud Keychain
does not sync, so trust stays on this Mac. The secret goes to
`/usr/bin/security` on stdin, never in argv. A damaged item, a locked or
missing keychain, or another platform raises `DeviceKeyUnavailable`; the
store never mints a replacement key silently. Evidence:
`test/sandbox-device-key.test.mjs` (throwaway keychain files, never the login
keychain): trust survives a restart, records from another key are not trusted,
the key cannot be exported, damaged items fail closed.

## Open gates (not shown)

- OS-level RSS cap for the script process (V8 old space and the QuickJS heap
  are capped; total RSS is not).
- OS process sandbox on Windows and Linux: `ProcessSandboxHost` refuses to
  run there.
- Shipped Mac app: an App Sandbox XPC service without network entitlements
  (supported route) instead of `sandbox-exec`; create the Keychain item with
  `SecItemAdd` under the app's own signature
  (`kSecAttrAccessibleWhenUnlockedThisDeviceOnly`, not synchronizable). The
  `security` CLI route trusts that tool in the item's ACL, so another process
  of the same user running `security` can read the key without a prompt.
- Tauri webview workers (WebView2, WebKitGTK, WKWebView) and the renderer CSP.
- WKWebView navigation delegate is not a network boundary; some native loader
  APIs are outside the MRK-9 coverage.
- Device key in the Windows and Linux credential stores (Mac only today).
- Delivering the Keychain key to a webview-hosted TrustStore over the native
  bridge.
- Wiring activation tokens to real native or trusted UI gestures in the Mac
  editor (`spikes/macos-editor`); it has no script UI yet.
- iOS execution stays inert (MRK-28, App Review).
- The MRK-22 language profile. Removing eval is hardening, not the profile.
- Independent security review.
