// Run with `pnpm test` (Node's test runner; Node strips the types).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { placeOf, workerOf } from '../src/lib/place.ts';

test('a worker is a place with no folder here, and a place says which worker it is', () => {
  const place = placeOf({ id: 'wk_1', label: 'edge-jetson' });
  assert.deepEqual(place, { id: 'worker:wk_1', name: 'edge-jetson', path: '', prompt: '' });
  assert.equal(workerOf(place), 'wk_1');
  assert.equal(
    workerOf({ id: 'p1', name: 'ant', path: 'E:/ant', prompt: '' }),
    null,
    'a folder on this computer is no worker',
  );
  assert.equal(workerOf(null), null);
});
