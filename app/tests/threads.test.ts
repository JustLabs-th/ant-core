import { test } from 'node:test';
import assert from 'node:assert/strict';
import { mergeThreads } from '../src/lib/threads.ts';

const notice = 'This Codex session uses a stricter sandbox or network policy than Queen requested.';

test('a thread Codex reports again keeps the policy notice the verified start gave it', () => {
  const known = { t1: { id: 't1', preview: '', cwd: 'C:/work', companyPolicyNotice: notice } };
  const merged = mergeThreads(known, [{ id: 't1', preview: 'hello', cwd: 'C:/work' }]);
  assert.equal(merged.t1.companyPolicyNotice, notice);
  assert.equal(merged.t1.preview, 'hello', 'the rest comes from Codex');
});

test('threads Codex reports are added without touching the others', () => {
  const known = { t1: { id: 't1', preview: 'one', cwd: 'C:/work' } };
  const merged = mergeThreads(known, [{ id: 't2', preview: 'two', cwd: 'C:/work' }]);
  assert.deepEqual(Object.keys(merged).sort(), ['t1', 't2']);
  assert.equal(merged.t2.companyPolicyNotice, undefined);
  assert.equal('t2' in known, false, 'the known threads are not changed');
});
