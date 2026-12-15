import { test } from 'node:test';
import assert from 'node:assert/strict';
import { samePath, promoteRecentProject, workspaceResults, changedFileRows } from '../src/lib/workspace.ts';

const local = { id: 'local', name: 'Core', path: '/work/core', prompt: '' };
const remote = { id: 'worker:w1', name: 'Build worker', path: '', prompt: '' };
const workers = [{ place: remote, online: true }];
const sessions = { local: [{ id: 'same', title: 'Local chat', updatedAt: 1 }], 'worker:w1': [{ id: 'same', title: 'Remote chat', updatedAt: 2 }] };
test('folder comparison retains existing platform-specific semantics', () => {
  assert.equal(samePath('C:/Code/Core/', 'c:/code/core'), true);
  assert.equal(samePath('/work/Core', '/work/core'), false);
});
test('recent workspace moves to front without mutating original order', () => {
  const list = [local, remote];
  assert.deepEqual(promoteRecentProject(list, remote.id), [remote, local]);
  assert.deepEqual(list, [local, remote]);
  assert.equal(promoteRecentProject(list, local.id), list);
});
test('search includes local and remote chats with scoped identities and recent ordering', () => {
  const rows = workspaceResults([local], workers, sessions, '', 'all');
  assert.equal(rows[0].project.id, remote.id);
  assert.notEqual(rows[0].key, rows[1].key);
  assert.equal(workspaceResults([local], workers, sessions, 'remote chat', 'local').length, 0);
  assert.equal(workspaceResults([local], workers, sessions, 'remote chat', 'remote')[0].session?.id, 'same');
  assert.equal(workspaceResults([local], workers, sessions, 'build worker', 'all').length, 2);
});
test('changed files are deduplicated and marked new, with fallback to engine edits', () => {
  assert.deepEqual(changedFileRows(['a.ts', 'a.ts'], ['b.ts'], ['ignored.ts']), [{path:'a.ts',created:false},{path:'b.ts',created:true}]);
  assert.deepEqual(changedFileRows([], [], ['src/a.ts']), [{path:'src/a.ts',created:false}]);
});
