import { test } from 'node:test';
import assert from 'node:assert/strict';
import { activityCounts, activitySummary, filterRuns, runCounts, runStateFromWork } from '../src/lib/activity-state.ts';

test('activity reports execution states separately and counts each displayed step', () => {
  const counts = activityCounts([{ status: 'running' }, { status: 'done' }, { status: 'failed' }, { status: 'stopped' }]);
  assert.deepEqual(counts, { total: 4, running: 1, done: 1, failed: 1, stopped: 1 });
  assert.equal(activitySummary(counts), '1 running · 1 done · 1 errors · 1 stopped');
  assert.equal(activitySummary(activityCounts([])), 'No activity');
});
test('terminal states preserve completed, failed and interrupted distinction', () => {
  assert.equal(runStateFromWork('done'), 'completed');
  assert.equal(runStateFromWork('failed'), 'error');
  assert.equal(runStateFromWork('stopped'), 'stopped');
  assert.equal(runStateFromWork('running'), 'running');
});
test('terminal filters retain original task order and separate stopped from errors', () => {
  const runs = [{ id: 'a', state: 'running' }, { id: 'b', state: 'error' }, { id: 'c', state: 'completed' }, { id: 'd', state: 'stopped' }, { id: 'e', state: 'error' }] as const;
  const list = [...runs];
  assert.deepEqual(runCounts(list), { running: 1, completed: 1, error: 2, stopped: 1 });
  assert.deepEqual(filterRuns(list, 'error').map(run => run.id), ['b', 'e']);
  assert.deepEqual(filterRuns(list, 'stopped').map(run => run.id), ['d']);
  assert.deepEqual(filterRuns(list, 'all'), list);
});
