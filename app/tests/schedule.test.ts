// Run with `pnpm test` (Node's test runner; Node strips the types).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { changeKind, describeWhen, fromSchedule, toSchedule, type When } from '../src/lib/schedule.ts';

const cron = (w: When) => toSchedule(w).cron;

test('each kind of schedule is a cron, and a cron reads back as the kind that wrote it', () => {
  const cases: [When, string][] = [
    [{ kind: 'daily', time: '08:30' }, '30 8 * * *'],
    [{ kind: 'weekdays', time: '08:00' }, '0 8 * * 1-5'],
    [{ kind: 'weekly', days: [5, 1], time: '17:45' }, '45 17 * * 1,5'],
    [{ kind: 'hourly', minute: 15 }, '15 * * * *'],
    [{ kind: 'minutes', minutes: 10 }, '*/10 * * * *'],
    [{ kind: 'cron', cron: ' 0 6 1 * * ' }, '0 6 1 * *'],
  ];
  for (const [when, expected] of cases) {
    assert.equal(cron(when), expected, describeWhen(when));
    const back = fromSchedule({ cron: expected });
    assert.equal(cron(back), expected, `${expected} reads back`);
  }
  assert.deepEqual(fromSchedule({ cron: '0 8 * * 1-5' }), { kind: 'weekdays', time: '08:00' });
  assert.deepEqual(fromSchedule({ cron: '0 6 1 * *' }), { kind: 'cron', cron: '0 6 1 * *' }, 'what no kind says stays as cron');
  assert.deepEqual(fromSchedule({}), { kind: 'manual' });
});

test('a schedule is described in a few words', () => {
  assert.equal(describeWhen({ kind: 'daily', time: '08:30' }), 'Every day at 08:30');
  assert.equal(describeWhen({ kind: 'weekly', days: [1, 3], time: '09:00' }), 'Mon, Wed at 09:00');
  assert.equal(describeWhen({ kind: 'minutes', minutes: 5 }), 'Every 5 minutes');
  assert.equal(describeWhen({ kind: 'manual' }), 'Run by hand');
});

test('changing the kind keeps the time, and a custom cron starts from what was there', () => {
  assert.deepEqual(changeKind({ kind: 'daily', time: '07:15' }, 'weekdays'), { kind: 'weekdays', time: '07:15' });
  assert.deepEqual(changeKind({ kind: 'daily', time: '07:15' }, 'weekly'), { kind: 'weekly', days: [1], time: '07:15' });
  assert.deepEqual(changeKind({ kind: 'hourly', minute: 5 }, 'daily'), { kind: 'daily', time: '09:00' }, 'no time to keep: the default');
  assert.deepEqual(changeKind({ kind: 'weekdays', time: '08:00' }, 'cron'), { kind: 'cron', cron: '0 8 * * 1-5' });
  assert.deepEqual(changeKind({ kind: 'manual' }, 'cron'), { kind: 'cron', cron: '0 9 * * *' });
});
