// MRK-23 / MRK-R11.AC2-AC3: host-mediated user activation.
//
// The host mints a token only inside its own handler for a real user gesture
// (a native control or a trusted UI event). A token is an opaque object whose
// authority lives in a host-private WeakMap, so it cannot be forged from a
// string, JSON, guest output or a structured clone. Each token is bound to one
// purpose and one target, expires quickly and is consumed on first use.

export const ACTIVATION_PURPOSES = Object.freeze(['trust-script', 'run-script', 'output-action']);

export class UserActivation {
  #grants = new WeakMap();
  #now;
  #ttlMs;

  constructor({ now = () => performance.now(), ttlMs = 5_000 } = {}) {
    this.#now = now;
    this.#ttlMs = ttlMs;
  }

  /** Call only from a host handler for a real user gesture. */
  mint({ purpose, target }) {
    if (!ACTIVATION_PURPOSES.includes(purpose)) throw new TypeError('Unknown activation purpose');
    if (typeof target !== 'string' || target.length < 1 || target.length > 512) throw new TypeError('Activation target must be a short string');
    const token = Object.freeze(Object.create(null));
    this.#grants.set(token, { purpose, target, expires: this.#now() + this.#ttlMs, used: false });
    return token;
  }

  /** True once, for the exact purpose and target, before expiry. */
  consume(token, { purpose, target }) {
    if (token === null || typeof token !== 'object') return false;
    const grant = this.#grants.get(token);
    if (!grant || grant.used) return false;
    grant.used = true; // a wrong-purpose attempt also burns the token
    return grant.purpose === purpose && grant.target === target && this.#now() <= grant.expires;
  }
}
