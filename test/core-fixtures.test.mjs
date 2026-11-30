import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import {createHash} from 'node:crypto';
import {formatProfile} from '../src/format.mjs';
const read=name=>fs.readFileSync(new URL(`../fixtures/${name}`,import.meta.url));
// MRK-13: the conformance corpora are pinned by hash (see fixtures/NOTICE.md).
test('CommonMark 0.31.2 and GFM 0.29 corpora match their pinned hashes',()=>{
 const sha=name=>createHash('sha256').update(read(name)).digest('hex');
 assert.equal(sha('commonmark-0.31.2.json'),'d431b29d97b6f73e69d547109cf5081578fac931e72afe95639ebe766c1b2a20');
 assert.equal(sha('gfm-0.29.json'),'f8c86c85c691c35bd1816ffd5ea522f1e1ba19b3ae1be340d832e95571909d02');
});
// The Rust core (core/tests/profile.rs) runs the same vectors.
test('JavaScript format dispatch agrees with the shared marker vectors',()=>{
 const cases=JSON.parse(read('format-markers-0.1.json'));
 assert.ok(cases.length>=15);
 for(const c of cases){
  const r=formatProfile(c.source,c.extension);
  assert.equal(r.enabled,c.enabled,c.name);
  assert.equal(r.version,c.version,c.name);
  assert.equal(r.diagnostics[0]?.code??null,c.code,c.name);
 }
});
test('Markright baseline corpus is complete and inert',()=>{
 const cases=JSON.parse(read('markright-baseline-0.1.json'));
 const names=new Set(cases.map(c=>c.name));
 assert.equal(names.size,cases.length,'unique names');
 for(const c of cases){
  for(const key of ['category','extension','markdown','html','extensions','diagnostics'])assert.ok(key in c,`${c.name} ${key}`);
  assert.doesNotMatch(c.html,/<(script|div|span|iframe|style|b>|img src=x)/i,c.name);
  assert.doesNotMatch(c.html,/<[^>]*\son[a-z]+=|href="javascript:/i,c.name);
  if(c.extension==='.md')assert.deepEqual(c.extensions,[],`${c.name}: .md is never reinterpreted`);
 }
});
