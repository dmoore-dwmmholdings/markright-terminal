// MRK-23 / MRK-R11.AC3: output sanitizer, inert renderer and action broker.
//
// Guest output is one JSON string. It is parsed strictly, validated against a
// closed, versioned node schema, and turned into a frozen host-owned tree.
// Nothing in that tree is a URL attribute, markup, handler or callable. The
// only side effects output can REQUEST are 'open-url' (https only) and
// 'copy-text' (write only; there is no clipboard read). The broker performs a
// request only with a host-minted 'output-action' activation for that exact
// node of that exact output, plus a host confirmation showing what will happen.

import { visit } from 'jsonc-parser';
import { utf8Length } from './protocol.mjs';

export const OUTPUT_VERSION = '0.1';
export const OUTPUT_LIMITS = Object.freeze({
  bytes: 64 * 1024, depth: 8, values: 8192, string: 8192, nodes: 256, columns: 16, rows: 256, items: 256, label: 256, url: 2048,
});
const FORBIDDEN_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
// C0/C1 controls except tab and newline, lone surrogates and bidi overrides.
const UNSAFE_TEXT = /[\u0000-\u0008\u000B-\u001F\u007F-\u009F]|[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/u;
const BIDI = /[؜‎‏‪-‮⁦-⁩]/u;

export class OutputRejected extends Error {
  constructor(message) { super(message); this.name = 'OutputRejected'; }
}
const fail = (m) => { throw new OutputRejected(m); };

/** Strict JSON with only objects, arrays and strings; no duplicates, no prototype keys. */
export function strictOutputJSON(source) {
  if (typeof source !== 'string') fail('Output is not a string');
  if (source.length > OUTPUT_LIMITS.bytes || utf8Length(source) > OUTPUT_LIMITS.bytes) fail('Output exceeds its byte quota');
  const stack = []; let values = 0;
  const count = () => { if (++values > OUTPUT_LIMITS.values) fail('Output has too many values'); };
  const begin = (keys) => { count(); stack.push(keys); if (stack.length > OUTPUT_LIMITS.depth) fail('Output nesting too deep'); };
  visit(source, {
    onObjectBegin: () => begin(new Set()),
    onArrayBegin: () => begin(null),
    onObjectEnd: () => stack.pop(),
    onArrayEnd: () => stack.pop(),
    onObjectProperty: (key) => {
      count();
      const keys = stack.at(-1);
      if (!keys || keys.has(key) || FORBIDDEN_KEYS.has(key)) fail('Duplicate or forbidden key');
      keys.add(key);
    },
    onLiteralValue: (value) => { count(); if (typeof value !== 'string') fail('Only string values are allowed'); if (value.length > OUTPUT_LIMITS.string) fail('Output string too long'); },
    onError: () => fail('Output is not strict JSON'),
  }, { disallowComments: true, allowTrailingComma: false, allowEmptyContent: false });
  return JSON.parse(source);
}

const isObj = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
function exact(value, keys) {
  if (!isObj(value)) fail('Expected an object');
  const own = Object.keys(value);
  if (own.length !== keys.length || own.some((k) => !keys.includes(k))) fail(`Expected exactly ${keys.join(', ')}`);
}
function text(v, max = OUTPUT_LIMITS.string) {
  if (typeof v !== 'string' || v.length > max || UNSAFE_TEXT.test(v)) fail('Unsafe or oversized text');
  return v;
}
function label(v) { const s = text(v, OUTPUT_LIMITS.label); if (BIDI.test(s) || s.trim() === '') fail('Unsafe action label'); return s; }
function strings(v, max) { if (!Array.isArray(v) || v.length > max) fail('Expected a bounded list'); return Object.freeze(v.map((s) => text(s))); }

/** Only https URLs without credentials, normalized by the URL parser. */
export function safeExternalURL(raw) {
  if (typeof raw !== 'string' || raw.length > OUTPUT_LIMITS.url || UNSAFE_TEXT.test(raw) || BIDI.test(raw) || /\s/.test(raw)) fail('Unsafe URL');
  // The WHATWG parser repairs `https:///host` and `https:\\host`; refuse
  // anything that is not literally scheme, two slashes and an authority.
  if (!/^https:\/\/[^/\\?#@]/i.test(raw) || raw.includes('\\')) fail('Malformed URL');
  let url;
  try { url = new URL(raw); } catch { fail('Malformed URL'); }
  if (url.protocol !== 'https:' || url.username || url.password || !url.hostname) fail('Only https URLs without credentials are allowed');
  return url.href;
}

function action(v) {
  if (!isObj(v)) fail('Action must be an object');
  if (v.type === 'open-url') { exact(v, ['type', 'url']); return Object.freeze({ type: 'open-url', url: safeExternalURL(v.url) }); }
  if (v.type === 'copy-text') { exact(v, ['type', 'text']); return Object.freeze({ type: 'copy-text', text: text(v.text) }); }
  return fail('Unknown action type');
}

let outputCounter = 0;
const issued = new WeakSet(); // only trees made by sanitizeOutput are actionable

/**
 * Validate guest output. Throws OutputRejected (fail closed, whole output) on
 * anything outside the schema. Returns a frozen tree with a host-assigned id.
 */
export function sanitizeOutput(source) {
  const value = strictOutputJSON(source);
  exact(value, ['version', 'nodes']);
  if (value.version !== OUTPUT_VERSION) fail('Unsupported output version');
  if (!Array.isArray(value.nodes) || value.nodes.length > OUTPUT_LIMITS.nodes) fail('Nodes must be a bounded list');
  let actions = 0;
  const nodes = value.nodes.map((node) => {
    if (!isObj(node)) fail('Node must be an object');
    switch (node.kind) {
      case 'text': exact(node, ['kind', 'text']); return Object.freeze({ kind: 'text', text: text(node.text) });
      case 'list': exact(node, ['kind', 'items']); return Object.freeze({ kind: 'list', items: strings(node.items, OUTPUT_LIMITS.items) });
      case 'table': {
        exact(node, ['kind', 'columns', 'rows']);
        const columns = strings(node.columns, OUTPUT_LIMITS.columns);
        if (columns.length < 1) fail('Table needs a column');
        if (!Array.isArray(node.rows) || node.rows.length > OUTPUT_LIMITS.rows) fail('Rows must be a bounded list');
        const rows = Object.freeze(node.rows.map((row) => { const r = strings(row, columns.length); if (r.length !== columns.length) fail('Row width mismatch'); return r; }));
        return Object.freeze({ kind: 'table', columns, rows });
      }
      case 'action': {
        exact(node, ['kind', 'label', 'action']);
        return Object.freeze({ kind: 'action', index: actions++, label: label(node.label), action: action(node.action) });
      }
      default: return fail('Unknown node kind');
    }
  });
  const tree = Object.freeze({ id: `out-${++outputCounter}-${globalThis.crypto.randomUUID()}`, version: OUTPUT_VERSION, nodes: Object.freeze(nodes) });
  issued.add(tree);
  return tree;
}

const ESCAPES = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };
const esc = (s) => s.replace(/[&<>"']/g, (c) => ESCAPES[c]);

/**
 * Render a sanitized tree as inert markup: a fixed tag set, no attributes
 * except a numeric data-mr-action index on buttons, and all text escaped.
 * No href, src, style, event handler or URL appears in the markup; an
 * action button's URL lives only in the host-side tree.
 */
export function renderInertHTML(output) {
  const parts = output.nodes.map((n) => {
    if (n.kind === 'text') return `<p>${esc(n.text)}</p>`;
    if (n.kind === 'list') return `<ul>${n.items.map((i) => `<li>${esc(i)}</li>`).join('')}</ul>`;
    if (n.kind === 'table') return `<table><thead><tr>${n.columns.map((c) => `<th>${esc(c)}</th>`).join('')}</tr></thead><tbody>${n.rows.map((r) => `<tr>${r.map((c) => `<td>${esc(c)}</td>`).join('')}</tr>`).join('')}</tbody></table>`;
    return `<button type="button" data-mr-action="${n.index}">${esc(n.label)}</button>`;
  });
  return `<div class="mr-output">${parts.join('')}</div>`;
}

export const actionTarget = (output, index) => `${output.id}#${index}`;

export class OutputActionBroker {
  #activation; #confirm; #openExternalURL; #writeClipboardText;

  /**
   * capabilities: openExternalURL(url) and writeClipboardText(text), supplied
   * by the native shell. confirm(request) shows the user exactly what happens
   * and resolves true only on an explicit accept.
   */
  constructor({ activation, confirm, openExternalURL, writeClipboardText }) {
    if (!activation || typeof confirm !== 'function') throw new TypeError('Broker needs activation and confirm');
    this.#activation = activation; this.#confirm = confirm;
    this.#openExternalURL = openExternalURL; this.#writeClipboardText = writeClipboardText;
  }

  async perform(output, index, activationToken) {
    if (!issued.has(output)) return { status: 'refused', reason: 'not-sanitized-output' };
    const node = output.nodes.find((n) => n.kind === 'action' && n.index === index);
    if (!node) return { status: 'refused', reason: 'unknown-action' };
    if (!this.#activation.consume(activationToken, { purpose: 'output-action', target: actionTarget(output, index) })) return { status: 'refused', reason: 'no-user-activation' };
    const request = node.action.type === 'open-url' ? { type: 'open-url', url: node.action.url } : { type: 'copy-text', text: node.action.text };
    let accepted = false;
    try { accepted = (await this.#confirm(Object.freeze({ ...request, label: node.label }))) === true; } catch { accepted = false; }
    if (!accepted) return { status: 'refused', reason: 'user-declined' };
    const capability = request.type === 'open-url' ? this.#openExternalURL : this.#writeClipboardText;
    if (typeof capability !== 'function') return { status: 'refused', reason: 'capability-unavailable' };
    await capability(request.type === 'open-url' ? request.url : request.text);
    return { status: 'performed', type: request.type };
  }
}
