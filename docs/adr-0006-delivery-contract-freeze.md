# ADR 0006: delivery contracts and dependency gates

Status: **Accepted** on 2026-11-30 by owner decision on MRK-12 ("Approve as proposed": ADR 0006 and Disegno MRK v3, including the OS floors). This freezes the contracts that implementation issues build against. It is not product acceptance, a release or permission to provision paid services; the open gates below stay open. Disegno MRK v3 is the matching version; its requirements MRK-R14, R15, R16, R17, R19 and R22 are approved.

Inputs: ADR 0001 (grammar, MRK-8), ADR 0002 and its evidence table (editor projection, MRK-9), ADR 0003 (execution, MRK-10), ADR 0004 (sync protocol, MRK-11), ADR 0005 (native declarative fallback, MRK-28 in review). Requirements: MRK-R14, R15, R16, R17, R19, R22 (context: R1-R5, R8, R10-R12, R18, R20, R21).

## Combined review of the spike evidence

| Spike | What the evidence shows | What it does not show |
| --- | --- | --- |
| MRK-8 grammar | Format 0.1 grammar, escaping and source rules; 652/652 CommonMark 0.31.2 examples on micromark and Comrak 0.59.0; 24 GFM fixtures with recorded differences; 3,301 native spans mapped to UTF-16 | Production parser, resolvers, renderer security, Swift FFI |
| MRK-9 editor | Active line plus enclosing fence/table on desktop (CodeMirror) and native iOS (UITextView); source and reading modes; selection continuity; BOM, mixed endings and UTF-16 bounds; desktop 1 MB p95 17.7 ms (Chromium) and 32 ms (WebKit), headless | Real OS IME, attended VoiceOver, physical devices, native p95, Windows/Linux shells |
| MRK-10 execution | QuickJS WASM with interruption, heap, stack and worker termination; no ambient APIs; strict JSON output; exact 64-bit declarative decoder; Apple guideline review (2.5.1, 2.5.2, 4.7) | Hard wall-clock caps inside the interpreter, native iOS runtime, App Review outcome |
| MRK-11 sync | Offline revision-race model; 11 demo-only Firestore Rules emulator checks; envelope, key epoch, enrollment, recovery and finalize proposals | Real Storage finalize, audited crypto, hostile-server tests, any cloud project |

The spikes agree with each other: the source text is authoritative, the parser core is shared, untrusted content is inert by default, and the cloud is optional. No spike result contradicts another spike's recommendation, so the recommendations can be frozen together.

## Decisions (proposed)

### 1. Supported operating systems (first release)

| Platform | Minimum | Architectures | Reason |
| --- | --- | --- | --- |
| iOS and iPadOS | 26.0 | arm64 | Liquid Glass controls are native from 26 (MRK-R15); spike deployment target is 26.0; simulator evidence on 26.5 and 27.2. Supports the current and previous major version. |
| macOS | 14.0 Sonoma | arm64, x86_64 | Spike target; system WebKit on 14 runs the CodeMirror candidate; Tauri 2 supports it. |
| Windows | 11 (23H2 or later), WebView2 Evergreen | x64, arm64 | Windows 10 reached end of support in October 2025; supporting it adds a test host for few users. |
| Linux | Ubuntu 24.04 LTS or equivalent with WebKitGTK 4.1 | x86_64 | Tauri 2 needs WebKitGTK 4.1; one named distribution keeps the test matrix small. Other distributions best effort. |

Trade-off: a wider floor (iOS 18, macOS 13, Windows 10) reaches more devices but needs Liquid Glass fallbacks on iOS and an extra Windows test host. The owner decides on MRK-12 whether to widen it.

### 2. Desktop framework

Tauri 2 shell, CodeMirror 6 source-authoritative editor, shared Rust core. Pinned research versions: `@codemirror/state` 6.7.6, `@codemirror/view` 6.43.15, `@lezer/markdown` 1.8.1, Comrak `=0.59.0`.

- Electron with the same editor is the fallback. Switch only on evidence: WebView2 or WebKitGTK fails the editor/IME/screen-reader flows that pass on macOS, or packaging/update fails on a target OS (MRK-26).
- Fully native per-OS editors are rejected for the first release: three editor integrations multiply source-map, IME and undo work.
- The JavaScript (micromark/remark) parser stays as a test oracle only. Comrak is the one production language definition.

### 3. iOS framework

Native Swift 6 (language mode 6), SwiftUI with UITextView/TextKit editing, and a narrow versioned C-ABI bridge to the shared Rust core. A web wrapper does not satisfy MRK-R15. The bridge is unbuilt: it must handle cancellation, UTF-8 ownership and bounded errors without unwinding across the ABI (MRK-13, MRK-20).

### 4. Execution runtime

- Desktop: QuickJS (research build `quickjs-emscripten` 0.32.0) in a killable worker or child process, with host profile 0.1 from ADR 0003 and strict JSON output. The cooperative 100 ms deadline is not a hard cap; the hard cap is process/worker termination (MRK-22, MRK-23).
- iOS: imported scripts stay inert. The bundled Swift declarative decoder (ADR 0005) is the calculator fallback. No JIT, no downloaded native code, no private API (MRK-R16.AC3). Native script execution waits for MRK-28 and an App Review outcome.
- JavaScriptCore is rejected as the portable untrusted runtime.

### 5. Sync and data contracts

- Format profile 0.1 (`docs/markright-format-0.1.md`) and the editor source contract (ADR 0002) are frozen as the build baseline. A change needs a new format version or a new ADR.
- Sync design: Firebase Authentication, Firestore metadata with conditional heads, Cloud Storage content-addressed blobs (ADR 0004). This is a design contract only. The encryption envelope stays a candidate until MRK-31 security review and test vectors.
- Local-client acceptance never needs a Firebase account (MRK-R14.AC5, MRK-R15.AC5).

### 6. Toolchain

Node 22 or later for tooling and tests (`package.json` engines), Rust stable with exact parser pins, Xcode with the iOS 26 SDK or later. Exact release toolchain versions are pinned when MRK-26/27 create release builds.

## Dependency gates

These stay open. Implementation can start against the proposed contracts, but nothing below is waived.

| Gate | Holder | Blocks |
| --- | --- | --- |
| Attended VoiceOver, Mac and iOS (MRK-R15.AC1, R21.AC2) | MRK-54 (owner task) | MRK-20 acceptance, MRK-27, MRK-33 |
| Real OS IME, desktop and iOS (MRK-R8.AC3) | MRK-55 (owner task) | MRK-20 acceptance, MRK-26, MRK-27 |
| Physical iPhone and iPad run (MRK-R15.AC4) | MRK-56 (owner task) | MRK-27 |
| Native iOS p95 on baseline hardware (MRK-R21.AC1) | MRK-57 (owner task) | MRK-27, MRK-33 |
| Windows WebView2 and Linux WebKitGTK editor parity | MRK-26 | Tauri commitment past the experiment; Electron fallback trigger |
| iOS execution and distribution policy (MRK-R16) | MRK-28 | Any iOS script execution |
| Crypto library audit, test vectors, security review (MRK-R19.AC2) | MRK-31 | Encrypted sync beta |
| Firebase project, region, budget cap, auth providers, retention, recovery UX (MRK-R17.AC3) | MRK-29 / MRK-31, owner decision before setup | Any cloud provisioning or paid service |
| Signing, notarization, store submission, release approval (MRK-R14.AC3, R22.AC3) | MRK-34, owner decision | Any release |
| Owner approval of this proposed freeze | MRK-12 decision | Marking Disegno MRK v3 approved |

Releases and paid service setup remain gated. This ADR creates no project, key, credential, deployment or release.

## Trade-offs recorded

- Freezing before MRK-54 (VoiceOver) evidence: an accessibility failure in UITextView or CodeMirror could force an editor contract change. Mitigation: source contract is editor-independent, and source-only mode stays as an escape hatch.
- Tauri over Electron: smaller runtime, native Rust core; cost is three system webviews to validate. Electron fallback is defined by evidence, not preference.
- Comrak as the only production parser: one language definition; cost is a Swift FFI bridge and a Rust build in the iOS app.
- iOS inert scripts: avoids App Review risk; cost is reduced calculator capability on iOS until MRK-28.
- High OS floors: smaller test matrix and native Liquid Glass; cost is reach on older devices.
