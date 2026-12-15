import { test } from 'node:test';
import assert from 'node:assert/strict';
import { parsePatch, collectReviewFiles, changeLabel } from '../src/lib/code-review.ts';

test('unified diff preserves hunk line numbers and counts header-like content correctly', () => {
  const parsed = parsePatch('--- a/a\n+++ b/a\n@@ -3,2 +3,2 @@\n---old\n+++new\n keep\n');
  assert.equal(parsed.mode, 'unified');
  assert.equal(parsed.added, 1);
  assert.equal(parsed.removed, 1);
  assert.deepEqual(parsed.rows.slice(3), [
    {type:'remove', text:'--old', old:3}, {type:'add', text:'++new', next:3}, {type:'context',text:'keep',old:4,next:4},
  ]);
});
test('added and deleted full text are not interpreted as unified patches', () => {
  assert.deepEqual(parsePatch('hello\n+literal\n', 'add'), {mode:'file',added:2,removed:0,rows:[{type:'add',text:'hello',next:1},{type:'add',text:'+literal',next:2}]});
  assert.equal(parsePatch('one\ntwo', 'delete').removed, 2);
  assert.equal(parsePatch('', 'add').rows.length, 0);
});
test('raw or binary patches never invent line counts', () => {
  assert.equal(parsePatch('Binary files differ').mode, 'raw');
  assert.equal(parsePatch('+not a hunk').added, 0);
});
test('only completed patches are collected, with stable order per path and distinct patch IDs', () => {
  const change = {path:'src/a.ts',diff:'abc',kind:{type:'add'}};
  const files = collectReviewFiles([
    {id:'one',state:'completed',files:[change]},
    {id:'two',state:'error',files:[{...change,path:'bad.ts'}]},
    {id:'three',state:'running',files:[change]},
    {id:'one',state:'completed',files:[{...change,path:'src\\a.ts',diff:'def'}]},
  ]);
  assert.equal(files.length,1);
  assert.deepEqual(files[0].patches.map(p=>p.change.diff),['abc','def']);
  assert.notEqual(files[0].patches[0].id,files[0].patches[1].id);
  assert.equal(changeLabel({ ...change, kind:{type:'update',movePath:'b.ts'} }), 'Renamed');
});
