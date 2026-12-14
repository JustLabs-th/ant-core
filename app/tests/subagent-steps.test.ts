import { test } from 'node:test';
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';

const hook = registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@/lib/command-text') {
      return nextResolve(new URL('../src/lib/command-text.ts', import.meta.url).href, context);
    }
    return nextResolve(specifier, context);
  },
});
const { segments } = await import('../src/lib/steps.ts');
hook.deregister();

test('Codex subagent activities are displayed in order with their model and status', () => {
  const activity = { type: 'subAgentActivity', agentPath: 'research', model: 'example-model' };
  const result = segments([
    { ...activity, id: 'start', kind: 'started' },
    { ...activity, id: 'contact', kind: 'interacted' },
    { ...activity, id: 'stop', kind: 'interrupted' },
    { ...activity, id: 'complete', kind: 'completed' },
  ], false);
  assert.equal(result.segments.length, 1);
  const work = result.segments[0];
  assert.equal(work.kind, 'work');
  assert.deepEqual(work.steps.map(({ label, status, detail }) => [label, status, detail]), [
    ['Started · research', 'done', 'example-model'],
    ['Contacted · research', 'done', 'example-model'],
    ['Interrupted · research', 'stopped', 'example-model'],
    ['Completed · research', 'done', 'example-model'],
  ]);
});

test('a running collaboration call updates the live line', () => {
  const result = segments([{ id: 'spawn', type: 'collabAgentToolCall', tool: 'spawnAgent', status: 'inProgress' }], true);
  assert.equal(result.live, 'Subagent · spawnAgent');
});

test('a command that exits non-zero is not shown as failed, but its exit code can be read', () => {
  // Codex itself reports a command that exits non-zero as `failed`.
  const ran = (extra: object) => segments([{ id: 'c', type: 'commandExecution', command: 'rg foo', aggregatedOutput: '', status: 'failed', exitCode: 1, ...extra }], false).segments[0];
  const step = (extra: object) => ran(extra).kind === 'work' ? (ran(extra) as { steps: { status: string; detail?: string }[] }).steps[0] : undefined;

  assert.deepEqual([step({ exitCode: 1 })?.status, step({ exitCode: 1 })?.detail], ['done', 'Exit code: 1'], 'no match is a result, not an error');
  assert.equal(step({ status: 'completed', exitCode: 0 })?.detail, undefined);
  assert.equal(step({ exitCode: 2, aggregatedOutput: 'boom' })?.detail, 'boom\nExit code: 2');
  assert.equal(step({ status: 'failed', exitCode: null })?.status, 'failed', 'a command that never got an exit code is still an error');
  assert.equal(step({ status: 'declined' })?.status, 'failed', 'so is one that was declined');
});
