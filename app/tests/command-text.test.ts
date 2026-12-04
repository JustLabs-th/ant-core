// Run with `pnpm test` (Node's test runner; Node strips the types).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { commandText, pickedSkill, turnOf } from '../src/lib/command-text.ts';

test('a message that starts with a skill name sends that skill along', () => {
  const commands = [
    { name: 'clear', kind: 'app' },
    { name: 'release', kind: 'skill', path: 'C:/work/.agents/skills/release/SKILL.md' },
  ];
  assert.deepEqual(pickedSkill('/release v2 today', commands), { name: 'release', path: 'C:/work/.agents/skills/release/SKILL.md' });
  assert.equal(pickedSkill('/clear', commands), undefined, 'an app command is not a skill');
  assert.equal(pickedSkill('please /release', commands), undefined, 'only at the start');
  assert.equal(pickedSkill('/releases', commands), undefined, 'the whole name');
});

test('a Codex command shows as typed, without the shell that runs it', () => {
  const item = {
    command: `"C:\\\\WINDOWS\\\\System32\\\\WindowsPowerShell\\\\v1.0\\\\powershell.exe" -Command 'git ls-remote https://git.example 2>&1'`,
    commandActions: [{ type: 'unknown', command: 'git ls-remote https://git.example 2>&1' }],
  };
  assert.equal(commandText(item), 'git ls-remote https://git.example 2>&1');
});

test('several parsed actions read as one line', () => {
  assert.equal(commandText({ command: 'x', commandActions: [{ command: 'cat a.txt' }, { command: 'ls' }] }), 'cat a.txt && ls');
});

test('an Ant engine command, with no actions, shows as reported', () => {
  assert.equal(commandText({ command: 'cargo test' }), 'cargo test');
  assert.equal(commandText({ command: 'cargo test', commandActions: [] }), 'cargo test');
  assert.equal(commandText({}), '');
});

test('a notice without a turn id joins the running turn, but never the starting placeholder', () => {
  assert.equal(turnOf({ turnId: 't1' }, 'starting'), 't1');
  assert.equal(turnOf({ turn: { id: 't2' } }, undefined), 't2');
  assert.equal(turnOf({}, 't3'), 't3');
  assert.equal(turnOf({}, 'starting'), undefined, 'a thread-wide notice while the turn starts makes no turn');
  assert.equal(turnOf({}, undefined), undefined);
});
