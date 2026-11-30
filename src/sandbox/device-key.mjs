// MRK-60 / MRK-R11.AC2: persistent per-device trust key.
//
// The TrustStore authenticates its records with an HMAC key. Before MRK-60
// that key lived only in memory, so every restart dropped all trust (safe, but
// unusable). A DeviceKeyStore loads the key from an OS credential store, or
// creates it there once, and hands the TrustStore a NON-extractable CryptoKey.
//
// MacKeychainDeviceKeyStore keeps 32 random bytes as a generic password in a
// file-based (legacy) macOS keychain, the login keychain by default. Such
// items are local to this Mac: iCloud Keychain only syncs data-protection
// items marked synchronizable, and this store never creates one. So the key,
// and with it every trust grant, never travels to another device.
//
// It drives /usr/bin/security. The secret is written on that tool's stdin
// (interactive mode), never in argv, so it does not appear in `ps`. Limits of
// this route, recorded as open gates: the item's ACL trusts the `security`
// tool, so another process of the same user that runs `security` can read it
// without a prompt; the shipped Mac app should create the item through
// SecItemAdd under its own code signature (kSecAttrAccessibleWhenUnlocked-
// ThisDeviceOnly, not synchronizable) and pass the key over the native bridge.

import { spawn } from 'node:child_process';

const subtle = globalThis.crypto.subtle;
export const SECURITY_TOOL = '/usr/bin/security';
export const DEFAULT_KEYCHAIN_SERVICE = 'com.dwmm.markright.trust-device-key';
export const DEFAULT_KEYCHAIN_ACCOUNT = 'trust-store-v1';
const KEY_HEX = /^[0-9a-f]{64}$/;
const NAME = /^[A-Za-z0-9][A-Za-z0-9._-]{0,127}$/;
const NOT_FOUND_EXIT = 44;

export class DeviceKeyUnavailable extends Error {
  constructor(message) { super(message); this.name = 'DeviceKeyUnavailable'; this.code = 'device-key-unavailable'; }
}

function importHMAC(raw) {
  return subtle.importKey('raw', raw, { name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
}

function hexToBytes(hex) { return Uint8Array.from(hex.match(/../g), (h) => parseInt(h, 16)); }

/** A key that lives only as long as the process. Trust is lost on restart (fails safe). */
export class MemoryDeviceKeyStore {
  #key = null;
  get source() { return 'memory'; }
  async loadOrCreate() {
    this.#key ??= await subtle.generateKey({ name: 'HMAC', hash: 'SHA-256' }, false, ['sign', 'verify']);
    return this.#key;
  }
}

function runSecurity(args, { stdin, timeoutMs = 10_000 } = {}) {
  return new Promise((resolve) => {
    let child;
    try {
      child = spawn(SECURITY_TOOL, args, { stdio: ['pipe', 'pipe', 'ignore'], env: {} });
    } catch { resolve({ code: -1, stdout: '' }); return; }
    const chunks = [];
    let size = 0;
    const timer = setTimeout(() => child.kill('SIGKILL'), timeoutMs);
    child.stdout.on('data', (c) => { size += c.length; if (size <= 4096) chunks.push(c); });
    child.on('error', () => { clearTimeout(timer); resolve({ code: -1, stdout: '' }); });
    child.on('close', (code) => { clearTimeout(timer); resolve({ code: code ?? -1, stdout: Buffer.concat(chunks).toString('utf8') }); });
    child.stdin.on('error', () => {});
    child.stdin.end(stdin ?? '');
  });
}

export class MacKeychainDeviceKeyStore {
  #service; #account; #keychain; #platform;

  /** keychain: optional path to a keychain file (tests use a throwaway one). */
  constructor({ service = DEFAULT_KEYCHAIN_SERVICE, account = DEFAULT_KEYCHAIN_ACCOUNT, keychain, platform = process.platform } = {}) {
    if (!NAME.test(service) || !NAME.test(account)) throw new TypeError('Keychain service and account must be short identifiers');
    if (keychain !== undefined && (typeof keychain !== 'string' || !keychain.startsWith('/') || /["\\\s]/.test(keychain))) throw new TypeError('Keychain path must be an absolute path without quotes, backslashes or spaces');
    this.#service = service; this.#account = account; this.#keychain = keychain; this.#platform = platform;
  }

  get source() { return 'macos-keychain'; }

  async #read() {
    const args = ['find-generic-password', '-s', this.#service, '-a', this.#account, '-w'];
    if (this.#keychain) args.push(this.#keychain);
    const { code, stdout } = await runSecurity(args);
    if (code === NOT_FOUND_EXIT) return null;
    const hex = stdout.trim();
    if (code !== 0) throw new DeviceKeyUnavailable('The Keychain refused to read the device key');
    if (!KEY_HEX.test(hex)) throw new DeviceKeyUnavailable('The Keychain item is not a Markright device key');
    return hex;
  }

  async #create() {
    const raw = globalThis.crypto.getRandomValues(new Uint8Array(32));
    const hex = Array.from(raw, (b) => b.toString(16).padStart(2, '0')).join('');
    raw.fill(0);
    const target = this.#keychain ? ` "${this.#keychain}"` : '';
    // Interactive mode reads the command on stdin, so the secret is not in argv.
    // Without -U an existing item is left alone; the read-back below then
    // returns whichever key won a concurrent first start.
    await runSecurity(['-i'], { stdin: `add-generic-password -s "${this.#service}" -a "${this.#account}" -l "Markright trust device key" -D "application password" -w "${hex}"${target}\n` });
  }

  /** Returns the non-extractable HMAC key, creating and storing it on first use. */
  async loadOrCreate() {
    if (this.#platform !== 'darwin') throw new DeviceKeyUnavailable(`No OS credential store is implemented for ${this.#platform}`);
    let hex = await this.#read();
    if (hex === null) {
      await this.#create();
      hex = await this.#read();
      if (hex === null) throw new DeviceKeyUnavailable('The Keychain did not store the device key');
    }
    const raw = hexToBytes(hex);
    try { return await importHMAC(raw); } finally { raw.fill(0); }
  }
}
