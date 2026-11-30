// MRK-60 / MRK-R11.AC1: OS-level process sandbox for the desktop script host.
//
// Route chosen for the research/desktop host (Node, the Tauri sidecar model):
// a fresh child process per run, started under a macOS Seatbelt profile with
// `/usr/bin/sandbox-exec`, plus the Node permission model as a second layer.
//
// Why Seatbelt here and not an App Sandbox XPC service: the supported Apple
// route for the shipped Mac app is an embedded XPC service (or helper) signed
// with `com.apple.security.app-sandbox` and WITHOUT `network.client` /
// `network.server`. That needs a signed app bundle and a native runtime in the
// service; the desktop host today is an unsigned Node process. Both routes are
// enforced by the same kernel Seatbelt policy engine. `sandbox-exec` is marked
// deprecated in its man page and SBPL is not a public API, so this module
// fails closed: if the binary, the profile or the platform is not what we
// expect, no script runs. See docs/sandbox-trust-boundary.md.
//
// The profile is deny-by-default. It allows only: exec of the one Node binary,
// read of that binary, the system libraries and the read-only paths the
// runtime needs, metadata of those paths' ancestor directories, sysctl reads,
// and a listing of "/". It allows no network
// (inbound, outbound, DNS, Unix sockets), no file writes, no fork, no exec of
// anything else, no Mach lookups and no IOKit.

import { realpathSync, statSync } from 'node:fs';

export const SANDBOX_EXEC_PATH = '/usr/bin/sandbox-exec';
export const OS_SANDBOX_ID = 'macos-seatbelt/1';

// System locations dyld and Node need to start. All read-only.
const SYSTEM_READ_SUBPATHS = Object.freeze(['/usr/lib', '/System/Library', '/System/Cryptexes', '/private/var/db/dyld']);

export class OSSandboxUnavailable extends Error {
  constructor(message) { super(message); this.name = 'OSSandboxUnavailable'; this.code = 'os-sandbox-unavailable'; }
}

/** SBPL string literal. Refuses anything that could break out of the literal. */
function sbplString(path) {
  if (typeof path !== 'string' || !path.startsWith('/') || path.length > 1024 || /["\\\u0000-\u001f\u007f]/.test(path)) {
    throw new OSSandboxUnavailable('Path cannot be expressed safely in a sandbox profile');
  }
  return `"${path}"`;
}

/** Canonical absolute path (Seatbelt matches resolved paths). */
export function canonicalPath(path) {
  try { return realpathSync(path); } catch { throw new OSSandboxUnavailable(`Sandbox path does not exist: ${path}`); }
}

/**
 * Build the deny-by-default Seatbelt profile for one script child.
 * nodePath and readPaths must already be canonical (see canonicalPath).
 */
export function macosSeatbeltProfile({ nodePath, readPaths }) {
  if (!Array.isArray(readPaths) || readPaths.length < 1 || readPaths.length > 32) throw new OSSandboxUnavailable('readPaths must list 1..32 paths');
  const node = sbplString(nodePath);
  const reads = readPaths.map((p) => `(subpath ${sbplString(p)})`).join(' ');
  // realpath() lstat()s every ancestor of a path it resolves: allow metadata
  // (not contents) of exactly those directories.
  const ancestors = new Set();
  for (const p of [nodePath, ...readPaths]) {
    for (let at = p.indexOf('/', 1); at !== -1; at = p.indexOf('/', at + 1)) ancestors.add(p.slice(0, at));
  }
  const metadata = [...ancestors].sort().map((p) => `(literal ${sbplString(p)})`).join(' ');
  const system = SYSTEM_READ_SUBPATHS.map((p) => `(subpath ${sbplString(p)})`).join(' ');
  return [
    '(version 1)',
    '(deny default)',
    `(allow process-exec (literal ${node}))`,
    `(allow file-read* (literal ${node}))`,
    `(allow file-read* ${system})`,
    `(allow file-read* ${reads})`,
    '(allow file-read-data (literal "/"))',
    ...(metadata ? [`(allow file-read-metadata ${metadata})`] : []),
    '(allow sysctl-read)',
    // Explicit, although deny-default already covers them: these are the
    // properties the tests assert, kept visible for review.
    '(deny network*)',
    '(deny file-write*)',
    '(deny process-fork)',
    '(deny mach-lookup)',
    '',
  ].join('\n');
}

/** Why the OS sandbox cannot be used here, or null when it can. */
export function osSandboxProblem({ platform = process.platform, sandboxExecPath = SANDBOX_EXEC_PATH } = {}) {
  if (platform !== 'darwin') return `No OS script sandbox is implemented for ${platform}`;
  try {
    const st = statSync(sandboxExecPath);
    if (!st.isFile()) return 'sandbox-exec is not a file';
  } catch { return 'sandbox-exec is not available'; }
  return null;
}
