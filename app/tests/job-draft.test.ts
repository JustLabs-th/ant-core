// Run with `pnpm test` (Node's test runner; Node strips the types).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { draftBody, draftOf, editBody, emptyDraft, hookUrl, runStarted, stillRunning, whenItRuns } from '../src/lib/job-draft.ts';

test('a scheduled job is sent trimmed, with its schedule and time zone', () => {
  const d = { ...emptyDraft('wk_1'), name: ' Morning ', prompt: ' Report. ', folder: ' /srv/build ', timeLimitMinutes: '10' };
  assert.deepEqual(draftBody(d), {
    name: 'Morning',
    worker_id: 'wk_1',
    trigger: 'schedule',
    schedule: '0 8 * * 1-5',
    time_zone: 'Asia/Bangkok',
    prompt: 'Report.',
    folder: '/srv/build',
    time_limit_minutes: 10,
    notify: 'failure',
  });
});

test('a webhook job has no schedule, and a time limit that is not a number goes as 0 for queen to refuse', () => {
  const body = draftBody({ ...emptyDraft('wk_1'), trigger: 'webhook', timeLimitMinutes: 'soon' });
  assert.equal('schedule' in body, false);
  assert.equal('time_zone' in body, false);
  assert.equal(body.time_limit_minutes, 0);
});

test('when a job runs reads as a person would say it', () => {
  const job = { id: 'j', name: 'x', description: '', model: '', worker_id: 'w', trigger: 'schedule', schedule: '0 8 * * *', time_zone: 'Asia/Bangkok', prompt: '', folder: '', enabled: true, next_run_at: null, notify: 'failure', time_limit_minutes: 30 } as const;
  assert.equal(whenItRuns(job), '0 8 * * * (Asia/Bangkok)');
  assert.equal(whenItRuns({ ...job, trigger: 'webhook' }), 'When its webhook is called');
  assert.equal(whenItRuns({ ...job, enabled: false }), 'Paused');
});

test('Run now says whether the run started, and a running run is followed', () => {
  const run = { id: 'r', trigger: 'manual', status: 'running', started_at: '', ended_at: null, answer: '', error: '' };
  assert.match(runStarted(run), /Run started/);
  assert.match(runStarted({ ...run, status: 'skipped' }), /previous run has not ended/);
  assert.equal(stillRunning([run]), true);
  assert.equal(stillRunning([{ ...run, status: 'completed' }]), false);
});

test('an edit starts from the job as it is and sends what the owner may change, keeping model and description', () => {
  const job = { id: 'job_1', name: 'Morning', description: 'Daily', model: 'fast', worker_id: 'wk_1', trigger: 'schedule', schedule: '0 8 * * *', time_zone: 'Asia/Bangkok', prompt: 'Report.', folder: '/srv', enabled: true, next_run_at: null, notify: 'always', time_limit_minutes: 15 } as const;
  const draft = { ...draftOf(job), name: ' Evening ', schedule: '0 18 * * *' };
  assert.deepEqual(editBody(draft), {
    name: 'Evening',
    schedule: '0 18 * * *',
    time_zone: 'Asia/Bangkok',
    prompt: 'Report.',
    folder: '/srv',
    time_limit_minutes: 15,
    notify: 'always',
    description: 'Daily',
    model: 'fast',
  });
});

test('the address a webhook is called at is the gateway and the job path', () => {
  assert.equal(hookUrl('https://queen.example/v1', '/v1/jobs/job_1/hook'), 'https://queen.example/v1/jobs/job_1/hook');
  assert.equal(hookUrl('https://queen.example/v1/', '/v1/jobs/job_1/hook'), 'https://queen.example/v1/jobs/job_1/hook');
  assert.equal(hookUrl(null, '/v1/jobs/job_1/hook'), '/v1/jobs/job_1/hook', 'without a gateway, the path alone');
  assert.equal(hookUrl('https://queen.example/v1', undefined), '');
  assert.equal(emptyDraft('wk_1', 'Europe/London').timeZone, 'Europe/London');
});
