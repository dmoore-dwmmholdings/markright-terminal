import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
// MRK-16: the shared structured-data corpus. The Rust core (core/tests/data.rs)
// checks the values and errors; this test keeps the corpus well formed.
const cases=JSON.parse(fs.readFileSync(new URL('../fixtures/data-blocks-0.1.json',import.meta.url)));
const codes=new Set(['data-empty','data-invalid-json','data-duplicate-key','data-too-deep','data-unsafe-integer','data-number-out-of-range','data-too-large','data-document-too-large','data-too-many-blocks','table-duplicate-column','table-too-many-columns','table-too-many-rows','table-header-mismatch','table-invalid-delimiter','table-row-shape','table-ambiguous-value']);
test('structured data corpus is complete and well formed',()=>{
 assert.ok(cases.length>=30);
 assert.equal(new Set(cases.map(c=>c.name)).size,cases.length,'unique names');
 for(const c of cases){
  for(const key of ['category','extension','markdown','data','errors','diagnostics'])assert.ok(key in c,`${c.name} ${key}`);
  if(c.extension==='.md'){
   assert.deepEqual(c.data,[],`${c.name}: .md is never reinterpreted`);
   assert.deepEqual(c.errors,[],c.name);
  }
  for(const e of c.errors){
   assert.ok(codes.has(e.code),`${c.name}: ${e.code}`);
   assert.ok(c.markdown.includes(e.text),`${c.name}: error text is source`);
   assert.ok(c.diagnostics.includes(e.code),`${c.name}: error is a diagnostic`);
  }
  // A block with an error never also exposes data under the same id.
  const bad=new Set(c.errors.map(e=>e.block));
  for(const d of c.data)assert.ok(!bad.has(d.id)||c.name==='duplicate-data-ids',`${c.name}: ${d.id}`);
 }
 const covered=new Set(cases.flatMap(c=>c.errors.map(e=>e.code)));
 for(const code of ['data-invalid-json','data-duplicate-key','data-unsafe-integer','table-ambiguous-value','table-row-shape'])assert.ok(covered.has(code),code);
});
// A typed table value never comes from an ordinary GFM table.
test('GFM tables are not data',()=>{
 const c=cases.find(c=>c.name==='gfm-table-is-not-data');
 assert.deepEqual(c.data,[]);
});
