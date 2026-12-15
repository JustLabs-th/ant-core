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
  /** Not on the form; an edit carries them over unchanged. */
  description: string;
  model: string;
}

export const emptyDraft = (workerId = '', timeZone = 'Asia/Bangkok'): JobDraft => ({
  name: '',
  workerId,
  trigger: 'schedule',
  schedule: '0 8 * * 1-5',
  timeZone,
  prompt: '',
  folder: '',
  timeLimitMinutes: '30',
  notify: 'failure',
  description: '',
  model: '',
});

/** The form for editing `job`, as it is now. */
export const draftOf = (job: Job): JobDraft => ({
  name: job.name,
  workerId: job.worker_id,
  trigger: job.trigger,
  schedule: job.schedule,
  timeZone: job.time_zone,
  prompt: job.prompt,
  folder: job.folder,
  timeLimitMinutes: String(job.time_limit_minutes),
  notify: job.notify as JobDraft['notify'],
  description: job.description,
  model: job.model,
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

/** What an edit sends: everything the owner may change. The worker and the trigger stay as they are. */
export function editBody(d: JobDraft) {
  const { worker_id: _worker, trigger: _trigger, ...rest } = draftBody(d);
  return { ...rest, description: d.description, model: d.model };
}

/** A job as queen lists it. */
export interface Job {
  id: string;
  name: string;
  description: string;
  model: string;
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
  if (run.status === 'running') return 'Run started on the worker. Its result appears below when it ends.';
  if (run.status === 'completed') return 'Run completed. Its result appears below.';
  return `Run reported: ${run.status}. Check its history for details.`;
}

/** Whether a job's runs are still being worked on, so the list is looked at again. */
export const stillRunning = (runs: JobRun[]) => runs.some(r => r.status === 'running');

/** The address another system calls to start a webhook job: queen's gateway (`https://…/v1`) and the job's path. */
export function hookUrl(gateway: string | null | undefined, hook: string | undefined): string {
  if (!hook) return '';
  const base = (gateway ?? '').replace(/\/+$/, '').replace(/\/v1$/, '');
  return `${base}${hook}`;
}
