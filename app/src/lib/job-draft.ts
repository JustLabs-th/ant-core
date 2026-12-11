/** A worker job as the form edits it, and what ant-queen's `/v1/jobs` takes (ant-queen `docs/worker-jobs.md`). */
export interface JobDraft {
  name: string;
  workerId: string;
  trigger: 'schedule' | 'webhook';
  schedule: string;
  timeZone: string;
  prompt: string;
  folder: string;
  timeLimitMinutes: string;
  notify: 'never' | 'failure' | 'always';
}

export const emptyDraft = (workerId = ''): JobDraft => ({
  name: '',
  workerId,
  trigger: 'schedule',
  schedule: '0 8 * * 1-5',
  timeZone: 'Asia/Bangkok',
  prompt: '',
  folder: '',
  timeLimitMinutes: '30',
  notify: 'failure',
});

/** The body to send. Queen checks the job and says what is wrong; this only shapes it. */
export function draftBody(d: JobDraft) {
  const minutes = Number.parseInt(d.timeLimitMinutes, 10);
  return {
    name: d.name.trim(),
    worker_id: d.workerId,
    trigger: d.trigger,
    ...(d.trigger === 'schedule' ? { schedule: d.schedule.trim(), time_zone: d.timeZone.trim() } : {}),
    prompt: d.prompt.trim(),
    folder: d.folder.trim(),
    time_limit_minutes: Number.isFinite(minutes) ? minutes : 0,
    notify: d.notify,
  };
}

/** A job as queen lists it. */
export interface Job {
  id: string;
  name: string;
  worker_id: string;
  trigger: 'schedule' | 'webhook';
  schedule: string;
  time_zone: string;
  prompt: string;
  folder: string;
  enabled: boolean;
  next_run_at: string | null;
  notify: string;
  time_limit_minutes: number;
  hook?: string;
}

/** One run of a job. */
export interface JobRun {
  id: string;
  trigger: string;
  status: string;
  started_at: string;
  ended_at: string | null;
  answer: string;
  error: string;
}

/** When a job runs, in a few words. */
export function whenItRuns(job: Job): string {
  if (!job.enabled) return 'Paused';
  if (job.trigger === 'webhook') return 'When its webhook is called';
  return `${job.schedule} (${job.time_zone})`;
}

/** What the person is told when they press Run now, from the run queen answered with. */
export function runStarted(run: JobRun): string {
  if (run.status === 'skipped') return 'Not started: the previous run has not ended yet.';
  return 'Run started on the worker. Its result appears below when it ends.';
}

/** Whether a job's runs are still being worked on, so the list is looked at again. */
export const stillRunning = (runs: JobRun[]) => runs.some(r => r.status === 'running');
