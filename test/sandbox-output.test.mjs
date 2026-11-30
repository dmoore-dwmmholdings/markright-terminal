// MRK-23 / MRK-R11.AC3 adversarial output tests: no navigation, clipboard
// read or native call without an explicit host-mediated user action.
import test from 'node:test';
import assert from 'node:assert/strict';
import { UserActivation } from '../src/sandbox/activation.mjs';
import { OutputActionBroker, OutputRejected, actionTarget, renderInertHTML, safeExternalURL, sanitizeOutput } from '../src/sandbox/output.mjs';

const out = (nodes, extra = {}) => JSON.stringify({ version: '0.1', nodes, ...extra });
const PAYLOADS = [
  '<script>alert(1)</script>', '<a href="javascript:alert(1)">x</a>', '<img src=x onerror=alert(1)>', '<iframe src="https://evil.example">',
  '<meta http-equiv="refresh" content="0;url=https://evil.example">', '<form action="https://evil.example"><button>go</button></form>',
  '"><svg onload=alert(1)>', "' onmouseover='alert(1)", '[x](https://evil.example)', '<style>@import url(https://evil.example)</style>',
];

test('text, list and table output render as inert escaped markup', () => {
  const tree = sanitizeOutput(out([
    { kind: 'text', text: PAYLOADS.join('\n') },
    { kind: 'list', items: PAYLOADS },
    { kind: 'table', columns: ['a', '<th onclick=x>'], rows: PAYLOADS.map((p) => [p, p]) },
    { kind: 'action', label: '<b onclick=alert(1)>Open</b>', action: { type: 'open-url', url: 'https://example.com/docs?a=1' } },
  ]));
  const html = renderInertHTML(tree);
  const tags = [...html.matchAll(/<\/?([a-z]+)([^>]*)>/g)];
  assert.ok(tags.length > 10);
  for (const [, name, attrs] of tags) {
    assert.ok(['div', 'p', 'ul', 'li', 'table', 'thead', 'tbody', 'tr', 'th', 'td', 'button'].includes(name), name);
    assert.ok(attrs === '' || attrs === ' class="mr-output"' || /^ type="button" data-mr-action="\d+"$/.test(attrs), attrs);
  }
  assert.ok(!html.includes('example.com/docs'), 'the action URL stays host-side, never in markup');
});

test('the schema is closed: unknown nodes, keys, types and versions fail closed', () => {
  const bad = [
    out([{ kind: 'html', html: '<b>x</b>' }]), out([{ kind: 'link', text: 'x', href: 'https://example.com' }]),
    out([{ kind: 'image', src: 'https://example.com/x.png' }]), out([{ kind: 'iframe', src: 'https://example.com' }]),
    out([{ kind: 'script', code: 'x()' }]), out([{ kind: 'native-call', api: 'keychain.read' }]),
    out([{ kind: 'text', text: 'x', onclick: 'y' }]), out([{ kind: 'text', text: 'x', style: 'position:fixed' }]),
    out([{ kind: 'table', columns: ['a'], rows: [['x', 'y']] }]), out([{ kind: 'table', columns: [], rows: [] }]),
    out([], { version: '0.2' }), out([], { script: 'x' }), '{"version":"0.1"}', '[]', '"x"', 'null',
    '{"version":"0.1","nodes":[{"kind":"text","text":1}]}', '{"version":"0.1","nodes":[{"kind":"text","text":true}]}',
    '{"version":"0.1","nodes":[{"kind":"text","text":null}]}', '{"version":"0.1","version":"0.1","nodes":[]}',
    '{"__proto__":{"polluted":"1"},"version":"0.1","nodes":[]}', '{"version":"0.1","nodes":[{"kind":"text","text":"x","constructor":"y"}]}',
    '{"version":"0.1","nodes":[],}', '{/*c*/"version":"0.1","nodes":[]}', '{"version":"0.1","nodes":[]} {}',
    out([{ kind: 'list', items: [[[[[[[['deep']]]]]]]] }]), out(Array(257).fill({ kind: 'text', text: 'x' })),
    out([{ kind: 'text', text: 'x'.repeat(8193) }]), out([{ kind: 'text', text: 'a\u0000b' }]), out([{ kind: 'text', text: '\ud800' }]),
    'x'.repeat(65 * 1024), 42, undefined,
  ];
  for (const source of bad) assert.throws(() => sanitizeOutput(source), OutputRejected, String(source).slice(0, 60));
  assert.equal(({}).polluted, undefined);
});

test('actions can only request https navigation or a clipboard write', () => {
  const action = (a, label = 'Go') => out([{ kind: 'action', label, action: a }]);
  for (const a of [
    { type: 'navigate', url: 'https://example.com' }, { type: 'read-clipboard' }, { type: 'paste' }, { type: 'eval', code: '1' },
    { type: 'native', api: 'openFile' }, { type: 'open-file', path: '/etc/passwd' }, { type: 'download', url: 'https://example.com/x' },
    { type: 'open-url', url: 'https://example.com', target: '_self' }, { type: 'copy-text', text: 'x', read: 'true' },
  ]) assert.throws(() => sanitizeOutput(action(a)), OutputRejected, a.type);
  for (const url of [
    'javascript:alert(1)', 'JAVASCRIPT:alert(1)', 'data:text/html,<script>1</script>', 'file:///etc/passwd', 'http://example.com',
    'markright://open?doc=x', 'x-apple.systempreferences:', 'https://user:pw@example.com', '//example.com', '/relative', 'https://exa mple.com',
    'https://example.com/‮gnp.exe', ' https://example.com', 'https:///nohost', 'https:\\\\evil.example', 'https://evil.example\\@good.example', `https://example.com/${'a'.repeat(2048)}`,
  ]) assert.throws(() => safeExternalURL(url), OutputRejected, url);
  assert.throws(() => sanitizeOutput(action({ type: 'copy-text', text: 'x' }, 'Pay ‮example')), OutputRejected);
  assert.throws(() => sanitizeOutput(action({ type: 'copy-text', text: 'x' }, '   ')), OutputRejected);
  assert.equal(safeExternalURL('https://EXAMPLE.com/a/../b'), 'https://example.com/b');
});

function brokerSetup({ confirm = async () => true, now } = {}) {
  const calls = [];
  const activation = new UserActivation(now ? { now, ttlMs: 1000 } : undefined);
  const broker = new OutputActionBroker({
    activation, confirm: async (r) => { calls.push(['confirm', r]); return confirm(r); },
    openExternalURL: async (url) => calls.push(['open', url]),
    writeClipboardText: async (text) => calls.push(['copy', text]),
    readClipboardText: async () => calls.push(['read']),
  });
  const tree = sanitizeOutput(out([
    { kind: 'text', text: 'x' },
    { kind: 'action', label: 'Docs', action: { type: 'open-url', url: 'https://example.com/docs' } },
    { kind: 'action', label: 'Copy', action: { type: 'copy-text', text: 'value 42' } },
  ]));
  const token = (index, output = tree) => activation.mint({ purpose: 'output-action', target: actionTarget(output, index) });
  return { calls, activation, broker, tree, token };
}

test('output actions never run without a host-minted user activation', async () => {
  const { calls, activation, broker, tree, token } = brokerSetup();
  for (const t of [undefined, null, 'output-action', {}, JSON.parse('{"purpose":"output-action"}'), activation.mint({ purpose: 'run-script', target: actionTarget(tree, 0) })]) {
    assert.equal((await broker.perform(tree, 0, t)).status, 'refused');
  }
  assert.equal((await broker.perform(tree, 0, token(1))).reason, 'no-user-activation', 'token for another action');
  const other = sanitizeOutput(out([{ kind: 'action', label: 'Docs', action: { type: 'open-url', url: 'https://example.com/docs' } }]));
  assert.equal((await broker.perform(tree, 0, token(0, other))).reason, 'no-user-activation', 'token for another output');
  const lookalike = JSON.parse(JSON.stringify(tree));
  assert.equal((await broker.perform(Object.freeze(lookalike), 0, token(0, lookalike))).reason, 'not-sanitized-output');
  assert.equal((await broker.perform(tree, 7, token(7))).reason, 'unknown-action');
  assert.deepEqual(calls, []);
});

test('expired, reused or declined activations perform nothing', async () => {
  let clock = 0;
  const declined = brokerSetup({ confirm: async () => false });
  assert.equal((await declined.broker.perform(declined.tree, 0, declined.token(0))).reason, 'user-declined');
  const throwing = brokerSetup({ confirm: async () => { throw new Error('dialog closed'); } });
  assert.equal((await throwing.broker.perform(throwing.tree, 0, throwing.token(0))).reason, 'user-declined');
  const truthy = brokerSetup({ confirm: async () => 'yes' });
  assert.equal((await truthy.broker.perform(truthy.tree, 0, truthy.token(0))).reason, 'user-declined');
  const timed = brokerSetup({ now: () => clock });
  const t = timed.token(0);
  clock = 5000;
  assert.equal((await timed.broker.perform(timed.tree, 0, t)).reason, 'no-user-activation');
  for (const s of [declined, throwing, truthy, timed]) assert.ok(!s.calls.some(([k]) => k !== 'confirm'));
});

test('an explicit, confirmed user action performs exactly the sanitized request once', async () => {
  const { calls, broker, tree, token } = brokerSetup();
  const t = token(0);
  assert.deepEqual(await broker.perform(tree, 0, t), { status: 'performed', type: 'open-url' });
  assert.equal((await broker.perform(tree, 0, t)).reason, 'no-user-activation', 'single use');
  assert.deepEqual(await broker.perform(tree, 1, token(1)), { status: 'performed', type: 'copy-text' });
  assert.deepEqual(calls.map(([k, v]) => [k, k === 'confirm' ? v.type : v]), [['confirm', 'open-url'], ['open', 'https://example.com/docs'], ['confirm', 'copy-text'], ['copy', 'value 42']]);
  assert.ok(!calls.some(([k]) => k === 'read'), 'no path reads the clipboard');
});
