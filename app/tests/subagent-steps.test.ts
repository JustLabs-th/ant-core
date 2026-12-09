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
