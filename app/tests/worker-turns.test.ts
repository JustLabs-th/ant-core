// Run with `npm test` (Node's test runner; Node strips the types).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { answered, applyNotice, emptySession, failTurn, running, startTurn } from '../src/lib/worker-turns.ts';

const event = (method: string, params: Record<string, unknown>) => ({ session: 's', kind: 'event' as const, body: { method, params } });

test('a turn streams its reply and ends when Codex says so', () => {
  let view = startTurn(emptySession(), 'Say hello');
  assert.equal(running(view), true);
  view = applyNotice(view, event('turn/started', { turn: { id: 'u1' } }));
  view = applyNotice(view, event('item/agentMessage/delta', { itemId: 'm', delta: 'Hel' }));
  view = applyNotice(view, event('item/agentMessage/delta', { itemId: 'm', delta: 'lo!' }));
  view = applyNotice(view, event('turn/completed', { turn: { id: 'u1', status: 'completed' } }));
  const turn = view.turns[0];
  assert.equal(turn.id, 'u1');
  assert.deepEqual(turn.items, [{ id: 'm', type: 'agentMessage', text: 'Hello!' }]);
  assert.equal(turn.status, 'completed');
  assert.equal(running(view), false);
});

test('a question waits for the person and is settled by the answer or the end of the turn', () => {
  let view = startTurn(emptySession(), 'list files');
  view = applyNotice(view, { session: 's', kind: 'question', body: { id: 50, method: 'item/commandExecution/requestApproval', params: { command: 'ls' } } });
  assert.deepEqual(view.turns[0].questions, [{ id: 50, kind: 'command', text: 'ls', options: [], state: 'requested' }]);
  assert.equal(answered(view, 50, false).turns[0].questions[0].state, 'denied');
  view = applyNotice(view, event('turn/completed', { turn: { status: 'completed' } }));
  assert.equal(view.turns[0].questions[0].state, 'resolved', 'an unanswered question cannot be answered after the turn');
});

test('the worker going offline and the session ending are shown', () => {
  let view = startTurn(emptySession(), 'go');
  view = applyNotice(view, event('worker/offline', {}));
  assert.equal(view.offline, true);
  view = applyNotice(view, { session: 's', kind: 'ended', reason: 'the worker did not come back' });
  assert.equal(view.ended, 'the worker did not come back');
  assert.equal(view.turns[0].status, 'interrupted');
});

test('a turn that could not start says why', () => {
  const view = failTurn(startTurn(emptySession(), 'go'), 'rate_limited');
  assert.deepEqual([view.turns[0].status, view.turns[0].error], ['failed', 'rate_limited']);
});
