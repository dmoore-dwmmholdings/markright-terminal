// MRK-23: sandbox and trust boundary (Disegno MRK-R11). See docs/sandbox-trust-boundary.md.
export * from './protocol.mjs';
export { defineRuntimeAdapter } from './runtime-interface.mjs';
export { SandboxHost } from './host.mjs';
export { UserActivation, ACTIVATION_PURPOSES } from './activation.mjs';
export { TrustStore, MemoryTrustStorage, scriptDigest, sha256, TRUST_SCHEMA } from './trust.mjs';
export { sanitizeOutput, renderInertHTML, OutputActionBroker, OutputRejected, safeExternalURL, actionTarget, OUTPUT_VERSION, OUTPUT_LIMITS } from './output.mjs';
export { ExecutionGate, RUN_TRIGGERS, NEVER_RUN_TRIGGERS } from './gate.mjs';
export { ProcessSandboxHost } from './process-host.mjs';
export { OS_SANDBOX_ID, OSSandboxUnavailable, macosSeatbeltProfile, osSandboxProblem } from './os-sandbox.mjs';
export { MacKeychainDeviceKeyStore, MemoryDeviceKeyStore, DeviceKeyUnavailable } from './device-key.mjs';
