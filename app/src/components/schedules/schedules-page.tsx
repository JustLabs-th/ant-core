import { useEffect, useState } from 'react';
import { CalendarClock, CheckIcon, LoaderCircle, PencilIcon, PlayIcon, PlusIcon, Trash2Icon } from 'lucide-react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import type { Project } from '@/components/dialogs/new-project-dialog';
import { ScrollArea } from '@/components/ui/scroll-area';

type Mode = 'default' | 'accept-edits' | 'plan' | 'auto';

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
  mode: Mode;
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
  mode: Mode;
}

const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const MODES: { id: Mode; label: string; hint: string }[] = [
  { id: 'plan', label: 'Plan', hint: 'Read-only: looks and reports, changes nothing. Never stops to ask.' },
  { id: 'accept-edits', label: 'Accept edits', hint: 'May edit files in the project; commands still wait for your approval.' },
  { id: 'default', label: 'Ask first', hint: 'Waits for your approval before edits and commands.' },
  { id: 'auto', label: 'Auto', hint: 'Edits and runs commands on its own. Still waits on secrets, files outside the project and destructive commands.' },
];

/** The schedule as the form shows it. */
type When =
  | { kind: 'daily'; time: string }
  | { kind: 'weekdays'; time: string }
  | { kind: 'weekly'; days: number[]; time: string }
  | { kind: 'hourly'; minute: number }
  | { kind: 'minutes'; minutes: number }
  | { kind: 'cron'; cron: string }
  | { kind: 'once'; at: string }
  | { kind: 'manual' };

const pad = (n: number) => String(n).padStart(2, '0');
const hm = (time: string) => {
  const [h = '9', m = '0'] = time.split(':');
  return { h: Number(h), m: Number(m) };
};

function toSchedule(w: When): { cron: string | null; fireAt: string | null } {
  switch (w.kind) {
    case 'daily': {
      const { h, m } = hm(w.time);
      return { cron: `${m} ${h} * * *`, fireAt: null };
    }
    case 'weekdays': {
      const { h, m } = hm(w.time);
      return { cron: `${m} ${h} * * 1-5`, fireAt: null };
    }
    case 'weekly': {
      const { h, m } = hm(w.time);
      return { cron: `${m} ${h} * * ${[...w.days].sort().join(',') || '1'}`, fireAt: null };
    }
    case 'hourly':
      return { cron: `${w.minute} * * * *`, fireAt: null };
    case 'minutes':
      return { cron: `*/${w.minutes} * * * *`, fireAt: null };
    case 'cron':
      return { cron: w.cron.trim(), fireAt: null };
    case 'once':
      return { cron: null, fireAt: w.at ? new Date(w.at).toISOString() : null };
    case 'manual':
      return { cron: null, fireAt: null };
  }
}

/** Reads a stored schedule back into the form; anything unusual stays as cron. */
function fromSchedule(t: Pick<Task, 'cron' | 'fireAt'>): When {
  if (t.fireAt) {
    const d = new Date(t.fireAt);
    return { kind: 'once', at: `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}` };
  }
  if (!t.cron) return { kind: 'manual' };
  const [min, hour, dom, mon, dow] = t.cron.trim().split(/\s+/);
  const num = (s?: string) => (s !== undefined && /^\d+$/.test(s) ? Number(s) : null);
  const minute = num(min);
  const every = /^\*\/(\d+)$/.exec(min ?? '');
  if (every && hour === '*' && dom === '*' && mon === '*' && dow === '*') return { kind: 'minutes', minutes: Number(every[1]) };
  if (minute !== null && hour === '*' && dom === '*' && mon === '*' && dow === '*') return { kind: 'hourly', minute };
  const h = num(hour);
  if (minute !== null && h !== null && dom === '*' && mon === '*') {
    const time = `${pad(h)}:${pad(minute)}`;
    if (dow === '*') return { kind: 'daily', time };
    if (dow === '1-5') return { kind: 'weekdays', time };
    if (dow && /^[0-6](,[0-6])*$/.test(dow)) return { kind: 'weekly', days: dow.split(',').map(Number), time };
  }
  return { kind: 'cron', cron: t.cron };
}

function describe(t: Task): string {
  const w = fromSchedule(t);
  switch (w.kind) {
    case 'daily':
      return `Every day at ${w.time}`;
    case 'weekdays':
      return `Weekdays at ${w.time}`;
    case 'weekly':
      return `${w.days.map(d => DAYS[d]).join(', ')} at ${w.time}`;
    case 'hourly':
      return `Every hour at :${pad(w.minute)}`;
    case 'minutes':
      return `Every ${w.minutes} minutes`;
    case 'cron':
      return `cron ${w.cron}`;
    case 'once':
      return `Once, ${new Date(w.at).toLocaleString()}`;
    case 'manual':
      return 'Run by hand';
  }
}

const when = (secs?: number | null) => (secs ? new Date(secs * 1000).toLocaleString() : '—');
const field = 'h-9 rounded-md border bg-transparent px-3 text-sm shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30';

function Editor({ initial, projects, onSaved, onCancel }: { initial: Task; projects: Project[]; onSaved: (list: Task[]) => void; onCancel: () => void }) {
  const [t, setT] = useState(initial);
  const [w, setW] = useState<When>(() => fromSchedule(initial));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const set = (change: Partial<Task>) => {
    setT(current => ({ ...current, ...change }));
    setError('');
  };
  const time = 'time' in w ? w.time : '09:00';
  const setKind = (kind: When['kind']) => {
    setError('');
    setW(
      kind === 'daily' || kind === 'weekdays'
        ? { kind, time }
        : kind === 'weekly'
          ? { kind, days: [1], time }
          : kind === 'hourly'
            ? { kind, minute: 0 }
            : kind === 'minutes'
              ? { kind, minutes: 30 }
              : kind === 'cron'
                ? { kind, cron: toSchedule(w).cron || '0 9 * * *' }
                : kind === 'once'
                  ? { kind, at: '' }
                  : { kind },
    );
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
      <div className="flex flex-wrap items-end gap-3 text-sm">
        <label className="flex flex-col gap-1.5">
          When
          <select aria-label="When" className={field} value={w.kind} onChange={e => setKind(e.target.value as When['kind'])}>
            <option value="daily">Every day</option>
            <option value="weekdays">Weekdays</option>
            <option value="weekly">On some days</option>
            <option value="hourly">Every hour</option>
            <option value="minutes">Every N minutes</option>
            <option value="cron">Custom (cron)</option>
            <option value="once">Once</option>
            <option value="manual">Only when I run it</option>
          </select>
        </label>
        {(w.kind === 'daily' || w.kind === 'weekdays' || w.kind === 'weekly') && (
          <label className="flex flex-col gap-1.5">
            Time
            <Input type="time" className="w-32" aria-label="Time" value={w.time} onChange={e => setW({ ...w, time: e.target.value })} />
          </label>
        )}
        {w.kind === 'hourly' && (
          <label className="flex flex-col gap-1.5">
            Minute past
            <Input type="number" min={0} max={59} className="w-24" aria-label="Minute" value={w.minute} onChange={e => setW({ ...w, minute: Number(e.target.value) })} />
          </label>
        )}
        {w.kind === 'minutes' && (
          <label className="flex flex-col gap-1.5">
            Minutes
            <select aria-label="Minutes" className={field} value={w.minutes} onChange={e => setW({ ...w, minutes: Number(e.target.value) })}>
              {[5, 10, 15, 20, 30].map(n => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
          </label>
        )}
        {w.kind === 'cron' && (
          <label className="flex flex-col gap-1.5">
            Cron (local time)
            <Input className="w-44 font-mono" aria-label="Cron" value={w.cron} onChange={e => setW({ ...w, cron: e.target.value })} placeholder="0 9 * * 1-5" spellCheck={false} />
          </label>
        )}
        {w.kind === 'once' && (
          <label className="flex flex-col gap-1.5">
            Date and time
            <Input type="datetime-local" className="w-56" aria-label="Date and time" value={w.at} onChange={e => setW({ ...w, at: e.target.value })} />
          </label>
        )}
      </div>
      {w.kind === 'weekly' && (
        <div className="flex flex-wrap gap-1" role="group" aria-label="Days">
          {[1, 2, 3, 4, 5, 6, 0].map(d => {
            const on = w.days.includes(d);
            return (
              <Button key={d} type="button" size="sm" variant={on ? 'default' : 'outline'} aria-pressed={on} onClick={() => setW({ ...w, days: on ? w.days.filter(x => x !== d) : [...w.days, d] })}>
                {DAYS[d]}
              </Button>
            );
          })}
        </div>
      )}
      <label className="flex flex-col gap-1.5 text-sm">
        Permission mode
        <select aria-label="Mode" className={field} value={t.mode} onChange={e => set({ mode: e.target.value as Mode })}>
          {MODES.map(m => (
            <option key={m.id} value={m.id} className="bg-popover text-popover-foreground">
              {m.label}
            </option>
          ))}
        </select>
        <span className="text-xs text-muted-foreground">{MODES.find(m => m.id === t.mode)?.hint}</span>
      </label>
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
    mode: 'plan',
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
                    {describe(t)} · {projectName(t.cwd)} · {MODES.find(m => m.id === t.mode)?.label}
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
