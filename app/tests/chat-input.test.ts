import { test } from 'node:test';
import assert from 'node:assert/strict';
import { MAX_ATTACHMENT_BYTES, mergeAttachments, isNearChatEnd } from '../src/lib/chat-input.ts';

const file = (name: string, size = 1, lastModified = 1) => ({ name, size, lastModified, type: 'text/plain' });
test('oversize attachments are rejected without losing valid selections', () => {
  const existing = [file('old.txt')];
  const allowed = file('allowed.txt', MAX_ATTACHMENT_BYTES);
  const result = mergeAttachments(existing, [file('large.txt', MAX_ATTACHMENT_BYTES + 1), allowed]);
  assert.deepEqual(result.files, [...existing, allowed]);
  assert.deepEqual(result.notices, ['large.txt: exceeds 10 MB']);
  assert.equal(existing.length, 1);
});
test('duplicate metadata is ignored while distinct revisions remain available', () => {
  const a = file('readme.txt');
  const b = file('readme.txt', 1, 2);
  const result = mergeAttachments([a], [a, b, b]);
  assert.deepEqual(result.files, [a, b]);
  assert.equal(result.notices.length, 2);
});
test('follow only near the bottom, including fractional scroll positions', () => {
  assert.equal(isNearChatEnd(1000, 621, 300), true);
  assert.equal(isNearChatEnd(1000, 620, 300), false);
  assert.equal(isNearChatEnd(100, 0, 200), true);
});
