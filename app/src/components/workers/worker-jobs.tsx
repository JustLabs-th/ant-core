import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { CalendarClock, Pause, Pencil, Play, Plus, Trash2, Webhook } from 'lucide-react';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { draftBody, draftOf, editBody, emptyDraft, runStarted, stillRunning, whenItRuns, type Job, type JobDraft, type JobRun } from '@/lib/job-draft';
import { createJob, deleteJob, jobRuns, listJobs, newJobSecret, runJob, setJobEnabled, updateJob } from '@/lib/jobs';
import type { Worker } from '@/lib/workers';

const selectClass = 'h-9 rounded-md border bg-transparent px-2 text-sm';

function Field({ label, children, hint }: { label: string; children: ReactNode; hint?: string }) {
  return (
    <label className="block space-y-1.5 text-sm">
      <span className="font-medium">{label}</span>
      {children}
      {hint && <span className="block text-xs text-muted-foreground">{hint}</span>}
    </label>
  );
}

/** A webhook's secret, shown once, with what the caller needs. */
function Secret({ secret, hook, onDone }: { secret: string; hook?: string; onDone: () => void }) {
  return (
    <div role="status" className="space-y-2 rounded-xl border p-4 text-sm">
      <p className="font-medium">Webhook secret, shown once</p>
      <p className="text-muted-foreground">
        Have the other system send POST requests to <code className="font-mono">{hook}</code> on your Ant Queen, signed with
        this secret (X-Hub-Signature-256, as Gitea and GitHub do).
      </p>
      <code className="block break-all rounded-md bg-muted p-2 font-mono text-xs">{secret}</code>
      <Button size="sm" variant="outline" onClick={onDone}>
        I saved it
      </Button>
    </div>
  );
}

/** Makes a job, or edits `editing`: then the worker and the trigger stay as they are. */
function JobForm({
  workers,
  editing,
  onMade,
  onCancel,
}: {
  workers: Worker[];
  editing?: Job;
  onMade: (made: { job: Job; secret?: string }) => void;
  onCancel: () => void;
}) {
  const [draft, setDraft] = useState<JobDraft>(editing ? draftOf(editing) : emptyDraft(workers[0]?.id));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const set = (change: Partial<JobDraft>) => setDraft(current => ({ ...current, ...change }));

  const save = async () => {
    setBusy(true);
    setError('');
    try {
      onMade(editing ? { job: await updateJob(editing.id, editBody(draft)) } : await createJob(draftBody(draft)));
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form
      className="space-y-4 rounded-xl border p-4"
      onSubmit={event => {
        event.preventDefault();
        void save();
      }}
    >
      <h3 className="text-sm font-semibold">{editing ? `Edit ${editing.name}` : 'New job'}</h3>
      <div className="grid gap-4 md:grid-cols-2">
        <Field label="Name">
          <Input value={draft.name} onChange={e => set({ name: e.target.value })} placeholder="Morning build report" required />
        </Field>
        <Field label="Worker">
          <select className={selectClass} value={draft.workerId} disabled={!!editing} onChange={e => set({ workerId: e.target.value })}>
            {workers.map(w => (
              <option key={w.id} value={w.id}>
                {w.label} ({w.id})
              </option>
            ))}
          </select>
        </Field>
        <Field label="Runs" hint={editing ? 'To change the worker or how it runs, remove the job and make it again.' : undefined}>
          <select
            className={selectClass}
            value={draft.trigger}
            disabled={!!editing}
            onChange={e => set({ trigger: e.target.value as JobDraft['trigger'] })}
          >
            <option value="schedule">On a schedule</option>
            <option value="webhook">When another system calls its webhook</option>
          </select>
        </Field>
        {draft.trigger === 'schedule' ? (
          <div className="grid grid-cols-2 gap-2">
            <Field label="Schedule (cron)" hint="minute hour day month weekday">
              <Input value={draft.schedule} onChange={e => set({ schedule: e.target.value })} className="font-mono" />
            </Field>
            <Field label="Time zone">
              <Input value={draft.timeZone} onChange={e => set({ timeZone: e.target.value })} />
            </Field>
          </div>
        ) : (
          <p className="self-end text-xs text-muted-foreground">
            The call's body reaches the agent as data beside the prompt. Anyone who can make the other system call it
            can steer what the body says.
          </p>
        )}
      </div>
      <Field label="What the agent should do">
        <Textarea value={draft.prompt} onChange={e => set({ prompt: e.target.value })} rows={4} required />
      </Field>
      <div className="grid gap-4 md:grid-cols-3">
        <Field label="Folder on the worker">
          <Input value={draft.folder} onChange={e => set({ folder: e.target.value })} placeholder="The worker's own folder" />
        </Field>
        <Field label="Time limit (minutes)">
          <Input value={draft.timeLimitMinutes} onChange={e => set({ timeLimitMinutes: e.target.value })} inputMode="numeric" />
        </Field>
        <Field label="E-mail me">
          <select className={selectClass} value={draft.notify} onChange={e => set({ notify: e.target.value as JobDraft['notify'] })}>
            <option value="failure">When a run fails</option>
            <option value="always">After every run</option>
            <option value="never">Never</option>
          </select>
        </Field>
      </div>
      <p className="text-xs text-muted-foreground">
        A run never waits for an answer: it may change anything in its folder on the worker, except deleting files or
        throwing work away.
      </p>
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      <div className="flex gap-2">
        <Button type="submit" size="sm" disabled={busy || !draft.workerId}>
          {busy ? 'Saving…' : editing ? 'Save changes' : 'Make job'}
        </Button>
        <Button type="button" size="sm" variant="outline" onClick={onCancel}>
          Cancel
        </Button>
      </div>
    </form>
  );
}

function Runs({ runs }: { runs: JobRun[] }) {
  if (runs.length === 0) return <p className="text-xs text-muted-foreground">No runs yet.</p>;
  return (
    <ol className="space-y-2">
      {runs.map(r => (
        <li key={r.id} className="rounded-lg border p-3 text-xs">
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant={r.status === 'completed' ? 'secondary' : r.status === 'running' ? 'outline' : 'destructive'}>{r.status}</Badge>
            <span className="text-muted-foreground">
              {new Date(r.started_at).toLocaleString()} · {r.trigger}
            </span>
          </div>
          {r.error && <p className="mt-2 text-destructive">{r.error}</p>}
          {r.answer && <p className="mt-2 max-h-40 overflow-auto whitespace-pre-wrap">{r.answer}</p>}
        </li>
      ))}
    </ol>
  );
}

/** The jobs this person made for workers they may drive: queen runs them on a schedule or a webhook, as them. */
export function WorkerJobs({ workers }: { workers: Worker[] }) {
  const [jobs, setJobs] = useState<Job[]>([]);
  const [error, setError] = useState('');
  const [making, setMaking] = useState(false);
  const [editing, setEditing] = useState<Job | null>(null);
  const [secret, setSecret] = useState<{ secret: string; hook?: string } | null>(null);
  const [opened, setOpened] = useState<string | null>(null);
  const [runs, setRuns] = useState<JobRun[]>([]);
  const [removing, setRemoving] = useState<string | null>(null);
  const [notice, setNotice] = useState<{ job: string; text: string } | null>(null);
  const [starting, setStarting] = useState<string | null>(null);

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
    try {
      await work();
      setError('');
    } catch (reason) {
      setError(String(reason));
    }
    void load();
  };

  const showRuns = async (id: string) => {
    if (opened === id) return setOpened(null);
    setOpened(id);
    await act(async () => setRuns(await jobRuns(id)));
  };

  // Run now answers at once; the run goes on on the worker. Say so, open its runs, and follow them until it ends.
  const runNow = async (job: Job) => {
    setStarting(job.id);
    try {
      const run = await runJob(job.id);
      setNotice({ job: job.id, text: runStarted(run) });
      setOpened(job.id);
      setRuns(await jobRuns(job.id));
      setError('');
    } catch (reason) {
      setError(String(reason));
    } finally {
      setStarting(null);
    }
  };

  useEffect(() => {
    if (!opened || !stillRunning(runs)) return;
    const again = setTimeout(() => {
      jobRuns(opened)
        .then(setRuns)
        .catch(reason => setError(String(reason)));
    }, 3000);
    return () => clearTimeout(again);
  }, [opened, runs]);

  const label = (id: string) => workers.find(w => w.id === id)?.label ?? id;

  return (
    <section aria-labelledby="jobs-title" className="space-y-3">
      <div className="flex items-end justify-between gap-3">
        <div>
          <h2 id="jobs-title" className="text-lg font-semibold">
            Jobs
          </h2>
          <p className="text-sm text-muted-foreground">Work your Ant Queen sends a worker by itself, as you, on a schedule or a webhook.</p>
        </div>
        {!making && !editing && (
          <Button size="sm" variant="outline" disabled={workers.length === 0} onClick={() => setMaking(true)}>
            <Plus aria-hidden="true" />
            New job
          </Button>
        )}
      </div>
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      {secret && <Secret secret={secret.secret} hook={secret.hook} onDone={() => setSecret(null)} />}
      {(making || editing) && (
        <JobForm
          key={editing?.id ?? 'new'}
          workers={workers}
          editing={editing ?? undefined}
          onCancel={() => {
            setMaking(false);
            setEditing(null);
          }}
          onMade={made => {
            setMaking(false);
            setEditing(null);
            if (made.secret) setSecret({ secret: made.secret, hook: made.job.hook });
            void load();
          }}
        />
      )}
      {jobs.length === 0 && !making && <p className="text-sm text-muted-foreground">You have no jobs yet.</p>}
      <ul className="space-y-3">
        {jobs.map(job => (
          <li key={job.id} className="space-y-3 rounded-xl border p-4">
            <div className="flex flex-wrap items-center gap-3">
              {job.trigger === 'webhook' ? <Webhook className="size-4 text-muted-foreground" aria-hidden="true" /> : <CalendarClock className="size-4 text-muted-foreground" aria-hidden="true" />}
              <div className="min-w-0 flex-1">
                <h3 className="truncate text-sm font-semibold">{job.name}</h3>
                <p className="truncate text-xs text-muted-foreground">
                  {label(job.worker_id)} · {whenItRuns(job)}
                  {job.enabled && job.next_run_at ? ` · next ${new Date(job.next_run_at).toLocaleString()}` : ''}
                </p>
              </div>
              <Button size="sm" variant="outline" disabled={starting === job.id} onClick={() => void runNow(job)}>
                <Play aria-hidden="true" />
                {starting === job.id ? 'Starting…' : 'Run now'}
              </Button>
              <Button size="sm" variant="outline" onClick={() => void act(() => setJobEnabled(job.id, !job.enabled))}>
                {job.enabled ? <Pause aria-hidden="true" /> : <Play aria-hidden="true" />}
                {job.enabled ? 'Pause' : 'Resume'}
              </Button>
              <Button
                size="sm"
                variant="ghost"
                onClick={() => {
                  setMaking(false);
                  setEditing(job);
                }}
              >
                <Pencil aria-hidden="true" />
                Edit
              </Button>
              <Button size="sm" variant="ghost" onClick={() => void showRuns(job.id)}>
                {opened === job.id ? 'Hide runs' : 'Runs'}
              </Button>
              {job.trigger === 'webhook' && (
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => void act(async () => setSecret({ secret: (await newJobSecret(job.id)).secret, hook: job.hook }))}
                >
                  New secret
                </Button>
              )}
              {removing === job.id ? (
                <Button
                  size="sm"
                  variant="destructive"
                  onClick={() =>
                    void act(async () => {
                      await deleteJob(job.id);
                      setRemoving(null);
                    })
                  }
                >
                  Remove for good
                </Button>
              ) : (
                <Button size="sm" variant="ghost" aria-label={`Remove ${job.name}`} onClick={() => setRemoving(job.id)}>
                  <Trash2 aria-hidden="true" />
                </Button>
              )}
            </div>
            {notice?.job === job.id && (
              <p role="status" className="text-xs text-muted-foreground">
                {notice.text}
              </p>
            )}
            {opened === job.id && <Runs runs={runs} />}
          </li>
        ))}
      </ul>
    </section>
  );
}
