import { test } from 'node:test';
import assert from 'node:assert/strict';
import { workerAvailable, workerDisplayState } from '../src/lib/worker-state.ts';
test('worker availability requires current authorization and an online report', () => {
  assert.equal(workerAvailable({online:true},true,''),true);
  assert.equal(workerAvailable({online:true},false,''),false);
  assert.equal(workerAvailable({online:true},true,'network failure'),false);
  assert.equal(workerAvailable({online:false},true,''),false);
  assert.equal(workerAvailable(undefined,true,''),false);
});
test('online discovery is distinct from a connected remote engine', () => {
  assert.equal(workerDisplayState({online:true},true,'',true,'ready'),'connected');
  assert.equal(workerDisplayState({online:true},true,'',true,'connecting'),'connecting');
  assert.equal(workerDisplayState({online:true},true,'',true,'error'),'connection-error');
  assert.equal(workerDisplayState({online:true},true,'',true,'browser'),'not-connected');
  assert.equal(workerDisplayState({online:false},true,'',true,'ready'),'offline');
  assert.equal(workerDisplayState(undefined,true,'',false,'ready'),'checking');
  assert.equal(workerDisplayState(undefined,true,'',true,'ready'),'unavailable');
  assert.equal(workerDisplayState({online:true},true,'failed',true,'ready'),'discovery-error');
  assert.equal(workerDisplayState({online:true},false,'',true,'ready'),'signed-out');
});
