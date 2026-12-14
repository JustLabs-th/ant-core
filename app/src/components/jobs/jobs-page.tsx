import { useCallback, useEffect, useState } from 'react';
import { CalendarClock, Pause, Pencil, Play, Plus, Trash2, Webhook, Workflow } from 'lucide-react';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { ScrollArea } from '@/components/ui/scroll-area';
import { JobDialog } from '@/components/jobs/job-dialog';
import { JobRuns } from '@/components/jobs/job-runs';
import { SecretDialog } from '@/components/jobs/secret-dialog';
import { useCompany } from '@/lib/company';
import { hookUrl, runStarted, whenItRuns, type Job } from '@/lib/job-draft';
import { deleteJob, listJobs, newJobSecret, runJob, setJobEnabled } from '@/lib/jobs';
import type { Worker } from '@/lib/workers';

/** Where a job runs and when, in a few words. */
function describeJob(job: Job, workerName: string) {
  return `${workerName} · ${whenItRuns(job)}${job.enabled && job.next_run_at ? ` · next ${new Date(job.next_run_at).toLocaleString()}` : ''}`;
}

/**
 * The jobs this person made for workers they may drive: ant-queen runs them on a schedule or a webhook, as them
 * (ant-queen `docs/worker-jobs.md`). A list of the jobs, and the selected job's runs beside it.
 */
export function JobsPage({ workers }: { workers: Worker[] }) {
  const gateway = useCompany().status.gateway;
  const [jobs, setJobs] = useState<Job[] | null>(null);
  const [error, setError] = useState('');
  const [selected, setSelected] = useState<string | null>(null);
  const [dialog, setDialog] = useState<'new' | Job | null>(null);
  const [secret, setSecret] = useState<{ job: string; secret: string; url: string } | null>(null);
  const [notice, setNotice] = useState('');
  // Bumped when a run starts, so the selected job's runs are read again.
  const [runsVersion, setRunsVersion] = useState(0);

  const load = useCallback(async () => {
    try {
      setJobs(await listJobs());
      setError('');
    } catch (reason) {
      setError(String(reason));
    }
  }, []);
  useEffect(() => void load(), [load]);

  const act = async (work: () => Promise<unknown>) => {
    setNotice('');
    try {
      await work();
      setError('');
    } catch (reason) {
      setError(String(reason));
    }
    void load();
  };
  const runNow = (job: Job) =>
    act(async () => {
      setNotice(runStarted(await runJob(job.id)));
      setSelected(job.id);
      setRunsVersion(v => v + 1);
    });

  const workerName = (id: string) => workers.find(w => w.id === id)?.label ?? id;
  const shown = jobs?.find(job => job.id === selected) ?? null;

  return (
    <ScrollArea className="flex-1">
      <div className="mx-auto w-full max-w-6xl space-y-6 p-6 lg:p-10">
        <header className="flex flex-wrap items-end justify-between gap-3">
          <div>
            <div className="mb-2 flex items-center gap-2 text-muted-foreground">
              <Workflow className="size-4" aria-hidden="true" />
              <span className="text-sm">Worker jobs</span>
            </div>
            <h1 id="page-title" className="text-2xl font-semibold">
              Jobs on workers
            </h1>
            <p className="mt-1 max-w-2xl text-sm text-muted-foreground">
              Work your Ant Queen sends a worker by itself, as you, on a schedule or when another system calls its
              webhook. A run never waits for an answer: it may change anything in the worker's folder, except deleting
              files or throwing work away.
            </p>
          </div>
          <Button disabled={workers.length === 0} onClick={() => setDialog('new')}>
            <Plus aria-hidden="true" />
            New job
          </Button>
        </header>

        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
        {notice && (
          <p role="status" className="text-sm text-muted-foreground">
            {notice}
          </p>
        )}
        {workers.length === 0 && (
          <p className="text-sm text-muted-foreground">
            You may not drive any worker yet. Ask your Ant Queen administrator to give you access to one.
          </p>
        )}

        <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_minmax(0,24rem)]">
          <ul aria-label="Jobs" className="space-y-3">
            {(jobs ?? []).map(job => (
              <li
                key={job.id}
                className={`rounded-xl border p-4 ${job.id === selected ? 'ring-2 ring-primary/40' : ''}`}
                data-job-id={job.id}
              >
                <div className="flex flex-wrap items-center gap-3">
                  {job.trigger === 'webhook' ? (
                    <Webhook className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
                  ) : (
                    <CalendarClock className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
                  )}
                  <button
                    type="button"
                    className="min-w-0 flex-1 text-left"
                    onClick={() => setSelected(job.id)}
                    aria-pressed={job.id === selected}
                  >
                    <span className="flex items-center gap-2">
                      <span className="truncate text-sm font-semibold">{job.name}</span>
                      {!job.enabled && <Badge variant="outline">Paused</Badge>}
                    </span>
                    <span className="block truncate text-xs text-muted-foreground">
                      {describeJob(job, workerName(job.worker_id))}
                    </span>
                    <span className="mt-1 line-clamp-2 text-xs text-muted-foreground">{job.prompt}</span>
                  </button>
                  <div className="flex flex-wrap items-center gap-1">
                    <Button size="sm" variant="outline" onClick={() => void runNow(job)}>
                      <Play aria-hidden="true" />
                      Run now
                    </Button>
                    <Button
                      size="sm"
                      variant="ghost"
                      aria-label={`${job.enabled ? 'Pause' : 'Resume'} ${job.name}`}
                      onClick={() => void act(() => setJobEnabled(job.id, !job.enabled))}
                    >
                      {job.enabled ? <Pause aria-hidden="true" /> : <Play aria-hidden="true" />}
                      {job.enabled ? 'Pause' : 'Resume'}
                    </Button>
                    <Button size="sm" variant="ghost" aria-label={`Edit ${job.name}`} onClick={() => setDialog(job)}>
                      <Pencil aria-hidden="true" />
                    </Button>
                    {job.trigger === 'webhook' && (
                      <Button
                        size="sm"
                        variant="ghost"
                        onClick={() =>
                          void act(async () => {
                            const made = await newJobSecret(job.id);
                            setSecret({ job: job.name, secret: made.secret, url: hookUrl(gateway, made.url) });
                          })
                        }
                      >
                        New secret
                      </Button>
                    )}
                    <Button
                      size="sm"
                      variant="ghost"
                      aria-label={`Remove ${job.name}`}
                      onClick={() =>
                        window.confirm(`Remove the job ${job.name} and its runs?`) &&
                        void act(async () => {
                          await deleteJob(job.id);
                          if (selected === job.id) setSelected(null);
                        })
                      }
                    >
                      <Trash2 aria-hidden="true" />
                    </Button>
                  </div>
                </div>
              </li>
            ))}
            {jobs?.length === 0 && !error && (
              <li className="rounded-xl border border-dashed p-6 text-sm text-muted-foreground">
                No jobs yet. A job is a prompt your Ant Queen sends a worker at set times, or when another system calls
                it; the answer is kept here and can come to you by e-mail.
              </li>
            )}
          </ul>

          <aside aria-label="Runs" className="space-y-3 lg:sticky lg:top-6 lg:self-start">
            {shown ? (
              <>
                <h2 className="text-sm font-semibold">Runs of {shown.name}</h2>
                <JobRuns jobId={shown.id} version={runsVersion} />
              </>
            ) : (
              <p className="rounded-xl border border-dashed p-6 text-sm text-muted-foreground">
                Pick a job to see its runs and what the agent answered.
              </p>
            )}
          </aside>
        </div>
      </div>

      {dialog && (
        <JobDialog
          workers={workers}
          editing={dialog === 'new' ? undefined : dialog}
          onClose={() => setDialog(null)}
          onSaved={made => {
            setDialog(null);
            setSelected(made.job.id);
            if (made.secret)
              setSecret({ job: made.job.name, secret: made.secret, url: hookUrl(gateway, made.job.hook) });
            void load();
          }}
        />
      )}
      {secret && (
        <SecretDialog job={secret.job} secret={secret.secret} url={secret.url} onClose={() => setSecret(null)} />
      )}
    </ScrollArea>
  );
}
