// Run with `pnpm test` (Node's test runner; Node strips the types).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { routeNotice } from '../src/lib/worker-notice.ts';

function recorder() {
  const heard: string[] = [];
  return {
    heard,
    listener: {
      event: (m: { method: string }) => heard.push(`event ${m.method}`),
      approval: (m: { id?: unknown }) => heard.push(`approval ${String(m.id)}`),
      unsupported: () => heard.push('unsupported'),
      disconnected: (reason?: string) => heard.push(`disconnected ${reason}`),
      refused: (why: string) => heard.push(`refused ${why}`),
    },
  };
}

test("a worker's notices reach the chat as this computer's Codex would say them", () => {
  const { heard, listener } = recorder();
  routeNotice(
    { session: 's1', kind: 'event', body: { method: 'turn/completed', params: {} } },
    's1',
    listener as never,
  );
  routeNotice(
    { session: 's1', kind: 'question', body: { id: 50, method: 'item/commandExecution/requestApproval', params: {} } },
    's1',
    listener as never,
  );
  routeNotice(
    { session: 's1', kind: 'refused', message: 'thread/archive is not allowed on a worker' },
    's1',
    listener as never,
  );
  routeNotice({ session: 's1', kind: 'ended', reason: 'your Drones policy changed' }, 's1', listener as never);
  assert.deepEqual(heard, [
    'event turn/completed',
    'approval 50',
    'refused thread/archive is not allowed on a worker',
    'disconnected your Drones policy changed',
  ]);
});

test("another session's notices, or any before the session opens, are not this chat's", () => {
  const { heard, listener } = recorder();
  routeNotice({ session: 's2', kind: 'event', body: { method: 'turn/completed' } }, 's1', listener as never);
  routeNotice({ session: 's1', kind: 'event', body: { method: 'turn/completed' } }, undefined, listener as never);
  assert.deepEqual(heard, []);
});
