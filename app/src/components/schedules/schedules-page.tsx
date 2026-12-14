import { useEffect, useState } from 'react';
import { CalendarClock, CheckIcon, LoaderCircle, PencilIcon, PlayIcon, PlusIcon, Trash2Icon } from 'lucide-react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import type { Project } from '@/components/dialogs/new-project-dialog';
import { ScrollArea } from '@/components/ui/scroll-area';
import { ScheduleFields, field } from '@/components/schedules/schedule-fields';
import { describeWhen, fromSchedule, toSchedule, type When } from '@/lib/schedule';

/** A task as stored: its skill (description, prompt) and its schedule. */
export interface Task {
  id: string;
  title: string;
  description: string;
  prompt: string;
  cwd: string;
  /** 5-field cron in local time. */
  cron?: string | null;
  /** One run at this moment (RFC 3339). */
  fireAt?: string | null;
  enabled: boolean;
  lastRun?: number | null;
  nextRun?: number | null;
  skillPath?: string | null;
}

/** What the backend sends when a task is due. */
export interface ScheduleFire {
  id: string;
  name: string;
  cwd: string;
  prompt: string;
}

/** A task's schedule in a few words. */
const describe = (t: Task) => describeWhen(fromSchedule(t));

const when = (secs?: number | null) => (secs ? new Date(secs * 1000).toLocaleString() : '—');

function Editor({ initial, projects, onSaved, onCancel }: { initial: Task; projects: Project[]; onSaved: (list: Task[]) => void; onCancel: () => void }) {
  const [t, setT] = useState(initial);
  const [w, setW] = useState<When>(() => fromSchedule(initial));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const set = (change: Partial<Task>) => {
    setT(current => ({ ...current, ...change }));
    setError('');
  };
  async function save() {
    setBusy(true);
    try {
      onSaved(await invoke<Task[]>('schedule_save', { task: { ...t, ...toSchedule(w), enabled: w.kind === 'once' ? true : t.enabled } }));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }
  return (
    <form
      aria-label={initial.id ? 'Edit task' : 'New task'}
      className="flex flex-col gap-3 rounded-xl border p-4"
      onSubmit={e => {
        e.preventDefault();
        void save();
      }}
    >
      <label className="flex flex-col gap-1.5 text-sm">
        Name
        <Input value={t.title} onChange={e => set({ title: e.target.value })} placeholder="Morning check" aria-label="Name" />
      </label>
      <label className="flex flex-col gap-1.5 text-sm">
        Description
        <Input value={t.description} onChange={e => set({ description: e.target.value })} placeholder="One line on what this task does" aria-label="Description" />
      </label>
      <label className="flex flex-col gap-1.5 text-sm">
        Project
        <select aria-label="Project" className={field} value={t.cwd} onChange={e => set({ cwd: e.target.value })}>
          {!t.cwd && <option value="">Choose a project</option>}
          {projects.map(p => (
            <option key={p.id} value={p.path} className="bg-popover text-popover-foreground">
              {p.name} — {p.path}
            </option>
          ))}
        </select>
      </label>
      <label className="flex flex-col gap-1.5 text-sm">
        What ant should do
        <textarea
          aria-label="Prompt"
          value={t.prompt}
          onChange={e => set({ prompt: e.target.value })}
          rows={5}
          placeholder="Run the tests and summarize anything that fails. Each run starts fresh, so say everything it needs to know."
          className="rounded-md border bg-transparent px-3 py-2 text-sm shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30"
        />
        <span className="text-xs text-muted-foreground">Saved as the task's own skill (SKILL.md). Each run starts with no memory of earlier runs.</span>
      </label>
      <ScheduleFields
        when={w}
        onChange={next => {
          setW(next);
          setError('');
        }}
      />
      <div className="flex items-center gap-2">
        <Button type="submit" disabled={busy}>
          {busy ? <LoaderCircle className="animate-spin" aria-hidden="true" /> : <CheckIcon aria-hidden="true" />}
          {initial.id ? 'Save task' : 'Add task'}
        </Button>
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
      </div>
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
    </form>
  );
}

/** Tasks ant runs by itself, each one a skill of its own, each run a new session. */
export function SchedulesPage({ projects, defaultCwd }: { projects: Project[]; defaultCwd?: string }) {
  const [list, setList] = useState<Task[] | null>(null);
  const [editing, setEditing] = useState<Task | null>(null);
  const [error, setError] = useState('');
  const [note, setNote] = useState('');

  useEffect(() => {
    if (isTauri()) invoke<Task[]>('schedules_list').then(setList, e => setError(String(e)));
  }, []);

  async function act(command: string, args: Record<string, unknown>, done?: string) {
    setError('');
    setNote('');
    try {
      setList(await invoke<Task[]>(command, args));
      if (done) setNote(done);
    } catch (e) {
      setError(String(e));
    }
  }
  const blank = (): Task => ({
    id: '',
    title: '',
    description: '',
    prompt: '',
    cwd: defaultCwd || projects[0]?.path || '',
    cron: '0 9 * * 1-5',
    fireAt: null,
    enabled: true,
  });
  const projectName = (cwd: string) => projects.find(p => p.path === cwd)?.name ?? cwd;
  const saved = (text: string) => (next: Task[]) => {
    setList(next);
    setEditing(null);
    setNote(text);
  };

  return (
    <ScrollArea className="flex-1">
      <div className="mx-auto w-full max-w-3xl space-y-6 p-6 lg:p-10">
        <header>
          <div className="mb-2 flex items-center gap-2 text-muted-foreground">
            <CalendarClock className="size-4" aria-hidden="true" />
            <span className="text-sm">Scheduled</span>
          </div>
          <h1 id="page-title" className="text-2xl font-semibold">
            Scheduled tasks
          </h1>
          <p className="mt-1 text-sm text-muted-foreground">
            Each task is a skill of its own that ant runs by itself in a new session of its project. Tasks run while Ant Code is open; one that came due while it was closed runs when it next opens.
          </p>
        </header>

        {!isTauri() && <p className="text-sm text-muted-foreground">Open the Ant Code app to schedule tasks.</p>}
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
        {note && (
          <p role="status" className="text-sm text-muted-foreground">
            {note}
          </p>
        )}
        {projects.length === 0 && <p className="text-sm text-muted-foreground">Add a project first: each task runs in one.</p>}

        <ul className="flex flex-col gap-2" aria-label="Tasks">
          {(list ?? []).map(t =>
            editing?.id === t.id ? (
              <li key={t.id}>
                <Editor initial={editing} projects={projects} onSaved={saved('Saved.')} onCancel={() => setEditing(null)} />
              </li>
            ) : (
              <li key={t.id} className="flex items-center gap-3 rounded-xl border px-4 py-3" data-schedule-id={t.id}>
                <input
                  type="checkbox"
                  aria-label={`${t.enabled ? 'Turn off' : 'Turn on'} ${t.title}`}
                  checked={t.enabled}
                  disabled={!t.cron && !t.fireAt}
                  onChange={() => void act('schedule_save', { task: { ...t, enabled: !t.enabled } })}
                />
                <div className="min-w-0 flex-1">
                  <div className="text-sm font-medium">{t.title}</div>
                  {t.description && <div className="truncate text-xs text-muted-foreground">{t.description}</div>}
                  <div className="truncate text-xs text-muted-foreground">
                    {describe(t)} · {projectName(t.cwd)}
                  </div>
                  <div className="text-xs text-muted-foreground" title={t.skillPath ?? undefined}>
                    Next: {t.enabled ? when(t.nextRun) : 'off'} · Last: {when(t.lastRun)}
                  </div>
                </div>
                <Button size="sm" variant="outline" aria-label={`Run ${t.title} now`} onClick={() => void act('schedule_run_now', { id: t.id }, `Started ${t.title}. It shows in the sidebar.`)}>
                  <PlayIcon aria-hidden="true" />
                  Run now
                </Button>
                <Button size="sm" variant="ghost" aria-label={`Edit ${t.title}`} onClick={() => setEditing(t)}>
                  <PencilIcon aria-hidden="true" />
                </Button>
                <Button size="sm" variant="ghost" aria-label={`Remove ${t.title}`} onClick={() => window.confirm(`Remove the task ${t.title} and its skill?`) && void act('schedule_remove', { id: t.id })}>
                  <Trash2Icon aria-hidden="true" />
                </Button>
              </li>
            ),
          )}
          {list?.length === 0 && !editing && <li className="text-sm text-muted-foreground">No tasks yet.</li>}
        </ul>

        {editing && !editing.id ? (
          <Editor initial={editing} projects={projects} onSaved={saved('Added.')} onCancel={() => setEditing(null)} />
        ) : (
          isTauri() &&
          projects.length > 0 && (
            <Button variant="outline" onClick={() => setEditing(blank())}>
              <PlusIcon aria-hidden="true" />
              New task
            </Button>
          )
        )}
      </div>
    </ScrollArea>
  );
}
