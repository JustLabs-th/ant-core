import { test } from 'node:test';
import assert from 'node:assert/strict';
import { ConnectionEpoch, OperationLocks, nextCursor, canFinishTurn, acceptedTurn } from '../src/lib/session-reliability.ts';

test('stale async results cannot commit after a connection boundary', async () => {
  const epoch = new ConnectionEpoch();
  const old = epoch.capture();
  let resolve!: () => void;
  const pending = new Promise<void>(done => { resolve = done; }).then(() => epoch.assertCurrent(old));
  epoch.advance();
  resolve();
  await assert.rejects(pending, /Connection changed/);
  assert.doesNotThrow(() => epoch.assertCurrent(epoch.capture()));
});
test('send locks reject concurrent work, allow separate sessions, and survive old finally blocks', () => {
  const locks = new OperationLocks();
  const old = locks.acquire('a');
  assert.throws(() => locks.acquire('a'), /already being submitted/);
  const other = locks.acquire('b');
  locks.release('b', other);
  locks.clear();
  const fresh = locks.acquire('a');
  locks.release('a', old);
  assert.equal(locks.has('a'), true);
  locks.release('a', fresh);
  assert.equal(locks.has('a'), false);
});
test('completion and late acknowledgement cannot overwrite a different active turn', () => {
  assert.equal(canFinishTurn('new', 'old'), false);
  assert.equal(canFinishTurn('starting', 'fast'), true);
  assert.equal(canFinishTurn('same', 'same'), true);
  assert.equal(acceptedTurn('starting','fast','completed'), undefined);
  assert.equal(acceptedTurn(undefined,'fast'), undefined);
  assert.equal(acceptedTurn('new','old'), 'new');
  assert.equal(acceptedTurn('starting','new','inProgress'), 'new');
});
test('pagination rejects loops rather than repeatedly reading the same page', () => {
  const seen = new Set<string>();
  assert.equal(nextCursor('a',seen),'a');
  assert.equal(nextCursor('b',seen),'b');
  assert.throws(()=>nextCursor('a',seen),/repeated pagination cursor/);
  assert.equal(nextCursor(null,seen),undefined);
});
