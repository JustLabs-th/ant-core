import { useRef, useState } from 'react';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { ScheduleFields, field } from '@/components/schedules/schedule-fields';
import { draftBody, draftOf, editBody, emptyDraft, type Job, type JobDraft } from '@/lib/job-draft';
import { createJob, updateJob } from '@/lib/jobs';
import { fromSchedule, toSchedule, type When, type WhenKind } from '@/lib/schedule';
import type { Worker } from '@/lib/workers';
import { validateWhen, validateJobFields } from '@/lib/job-dashboard';

/** What a job's schedule may be: a cron (queen runs no job more than once a minute) read in the job's time zone. */
const KINDS: WhenKind[] = ['daily', 'weekdays', 'weekly', 'hourly', 'minutes', 'cron'];

const browserTimeZone = () => Intl.DateTimeFormat().resolvedOptions().timeZone || 'Asia/Bangkok';

function Field({ label, hint, children }: { label: string; hint?: string; children: React.ReactNode }) {
  return (
    <label className="flex flex-col gap-1.5 text-sm">
      <span className="font-medium">{label}</span>
      {children}
      {hint && <span className="text-xs text-muted-foreground">{hint}</span>}
    </label>
  );
}

/**
 * Makes a job, or edits `editing`: then the worker and how it runs stay as they are (to change those, remove the job
 * and make it again, so a webhook secret and the runs stay with what they were for).
 */
export function JobDialog({
  workers,
  editing,
  onSaved,
  onClose,
}: {
  workers: Worker[];
  editing?: Job;
  onSaved: (made: { job: Job; secret?: string }) => void;
  onClose: () => void;
}) {
  const [draft, setDraft] = useState<JobDraft>(() =>
    editing ? draftOf(editing) : emptyDraft(workers[0]?.id, browserTimeZone()),
  );
  const [when, setWhen] = useState<When>(() =>
    editing?.schedule ? fromSchedule({ cron: editing.schedule }) : { kind: 'weekdays', time: '08:00' },
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const lock = useRef(false);
  const set = (change: Partial<JobDraft>) => {
    setDraft(current => ({ ...current, ...change }));
    setError('');
  };

  const save = async () => {
    if (lock.current) return;
    const problem = validateJobFields(draft) || (draft.trigger === 'schedule' ? validateWhen(when) : '');
    if (problem) { setError(problem); return; }
    lock.current = true;
    setBusy(true);
    setError('');
    try {
      const complete = { ...draft, schedule: toSchedule(when).cron ?? '' };
      onSaved(
        editing ? { job: await updateJob(editing.id, editBody(complete)) } : await createJob(draftBody(complete)),
      );
    } catch (reason) {
      setError(String(reason));
    } finally {
      lock.current = false;
      setBusy(false);
    }
  };

  return (
    <Dialog open onOpenChange={open => !open && !lock.current && onClose()}>
      <DialogContent className="max-h-[90svh] max-w-2xl overflow-y-auto">
        <form
          className="flex flex-col gap-4"
          onSubmit={event => {
            event.preventDefault();
            void save();
          }}
        >
          <DialogHeader>
            <DialogTitle>{editing ? `Edit ${editing.name}` : 'New job'}</DialogTitle>
            <DialogDescription>
              {editing
                ? 'To change the worker or how it runs, remove the job and make it again.'
                : 'A prompt your Ant Queen sends a worker at set times, or when another system calls it.'}
            </DialogDescription>
          </DialogHeader>
          <div className="space-y-4 px-4">
            <Field label="Name">
              <Input
                value={draft.name}
                onChange={e => set({ name: e.target.value })}
                placeholder="Morning build report"
                required
                autoFocus
              />
            </Field>
            <div className="grid gap-4 sm:grid-cols-2">
              <Field label="Worker">
                <select
                  className={field}
                  value={draft.workerId}
                  disabled={!!editing}
                  onChange={e => set({ workerId: e.target.value })}
                >
                  {editing && !workers.some(worker => worker.id === editing.worker_id) && <option value={editing.worker_id}>{editing.worker_id} (unavailable)</option>}
                  {workers.map(w => (
                    <option key={w.id} value={w.id}>
                      {w.label}
                      {w.online ? '' : ' (offline)'}
                    </option>
                  ))}
                </select>
              </Field>
              <Field label="Runs">
                <select
                  className={field}
                  value={draft.trigger}
                  disabled={!!editing}
                  onChange={e => set({ trigger: e.target.value as JobDraft['trigger'] })}
                >
                  <option value="schedule">On a schedule</option>
                  <option value="webhook">When another system calls its webhook</option>
                </select>
              </Field>
            </div>
            {draft.trigger === 'schedule' ? (
              <div className="space-y-3">
                <ScheduleFields when={when} onChange={setWhen} kinds={KINDS} cronLabel="Cron (in the time zone)" />
                <Field label="Time zone" hint="The schedule is read in this time zone, for example Asia/Bangkok.">
                  <Input
                    value={draft.timeZone}
                    onChange={e => set({ timeZone: e.target.value })}
                    className="max-w-xs"
                    spellCheck={false}
                  />
                </Field>
              </div>
            ) : (
              <p className="text-xs text-muted-foreground">
                The body of each call reaches the agent as data beside the prompt. Anyone who can make the other system
                call it can steer what the body says.
              </p>
            )}
            <Field label="What the agent should do">
              <Textarea value={draft.prompt} onChange={e => set({ prompt: e.target.value })} rows={5} required />
            </Field>
            <div className="grid gap-4 sm:grid-cols-3">
              <Field label="Folder on the worker" hint="Empty: the worker's own folder.">
                <Input value={draft.folder} onChange={e => set({ folder: e.target.value })} />
              </Field>
              <Field label="Time limit (minutes)">
                <Input
                  value={draft.timeLimitMinutes}
                  onChange={e => set({ timeLimitMinutes: e.target.value })}
                  inputMode="numeric"
                />
              </Field>
              <Field label="E-mail me">
                <select
                  className={field}
                  value={draft.notify}
                  onChange={e => set({ notify: e.target.value as JobDraft['notify'] })}
                >
                  <option value="failure">When a run fails</option>
                  <option value="always">After every run</option>
                  <option value="never">Never</option>
                </select>
              </Field>
            </div>
            {error && (
              <p role="alert" className="text-sm text-destructive">
                {error}
              </p>
            )}
          </div>
          <DialogFooter>
            <Button type="button" variant="outline" disabled={busy} onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" disabled={busy || !draft.workerId}>
              {busy ? 'Saving…' : editing ? 'Save changes' : 'Make job'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
