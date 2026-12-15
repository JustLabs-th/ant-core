import { test } from 'node:test';
import assert from 'node:assert/strict';
import { approvalKind, approvalKey, approvalTitle, canRememberApproval, approvalOutcome, expirePendingApprovals } from '../src/lib/approval-state.ts';
test('permission requests are distinct and do not offer session-wide access', () => {
  assert.equal(approvalKind('item/permissions/requestApproval'), 'permissions');
  assert.equal(approvalKind('item/fileChange/requestApproval'), 'files');
  assert.equal(approvalKind('item/tool/requestUserInput'), 'question');
  assert.equal(approvalTitle('permissions'), 'Allow additional access?');
  assert.equal(canRememberApproval({kind:'permissions',remember:'network'}), false);
  assert.equal(canRememberApproval({kind:'question',remember:'anything'}), false);
  assert.equal(canRememberApproval({kind:'command',remember:'git status'}), true);
  assert.equal(canRememberApproval({kind:'files',remember:' '}), false);
});
test('queue identity includes the turn and request ID', () => {
  assert.notEqual(approvalKey('a','b:c'), approvalKey('a:b','c'));
  assert.notEqual(approvalKey('turn:1','7'), approvalKey('turn:2','7'));
});
test('history distinguishes confirmed decisions from engine resolution', () => {
  assert.equal(approvalOutcome({state:'resolved',decision:'approve'}), 'Resolved by engine');
  assert.equal(approvalOutcome({state:'approved',kind:'command',decision:'always'}), 'Approved for session');
  assert.equal(approvalOutcome({state:'approved',kind:'permissions',decision:'approve'}), 'Approved for turn');
  assert.equal(approvalOutcome({state:'denied',kind:'question'}), 'Skipped');
  assert.equal(approvalOutcome({state:'approved'}), 'Approved');
});

test('connection loss expires unanswered cards but preserves decisions', () => {
  const requests = [{ id: '1', command: 'test', state: 'requested' as const }, { id: '2', command: 'build', state: 'approved' as const }];
  const next = expirePendingApprovals(requests)!;
  assert.equal(next[0].state, 'expired');
  assert.equal(next[1], requests[1]);
  assert.equal(approvalOutcome(next[0]), 'Connection ended · decision not confirmed');
  assert.equal(expirePendingApprovals(next), next);
});
