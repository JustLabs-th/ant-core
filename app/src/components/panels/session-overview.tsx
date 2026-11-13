import { useEffect, useRef, useState, type ReactNode } from 'react';
import { BrainIcon, CheckIcon, GraduationCapIcon, PlusIcon, SparklesIcon, FolderIcon, LaptopIcon, TerminalIcon, XIcon, type LucideIcon } from 'lucide-react';
import type { SandboxRunData } from '@/components/chat/sandbox-run';
import type { Project } from '@/components/dialogs/new-project-dialog';
import { formatTokens } from '@/components/chat/turn-activity';
import { useChanges } from '@/lib/changes';
import { Markdown } from '@/components/chat/markdown';
import { codex, useCodex, type SlashCommand, type ThreadUsage } from '@/lib/codex';
import { SaveSkillDialog } from '@/components/dialogs/save-skill-dialog';
import { EditTextDialog } from '@/components/dialogs/edit-text-dialog';
import { invoke } from '@tauri-apps/api/core';
import { ScrollArea } from '@/components/ui/scroll-area';


/** The Context box of a chat: reads what the engine reported and lets the person compact the chat. */
function ContextBox({ threadId, running }: { threadId: string | null; running: boolean }) {
  const engine = useCodex();
  const [compacting, setCompacting] = useState(false);

  async function compact() {
    if (!threadId) return;
    setCompacting(true);
    try {
      await codex.compact(threadId);
    } catch (error) {
      codex.report(error);
    } finally {
      setCompacting(false);
    }
  }

  // The compaction itself runs as a turn: it is going on while the chat says "Compacting context".
  const busy = compacting || (threadId ? (engine.messages[threadId] ?? []).some(message => message.activity === 'Compacting context') : false);
  return <ContextView usage={threadId ? engine.usage[threadId] : undefined} running={running && !busy} compacting={busy} onCompact={() => void compact()} />;
}

/** How much of the model's window the chat fills, as the engine counts it. */
export function ContextView({ usage, running, compacting, onCompact }: { usage?: ThreadUsage; running: boolean; compacting: boolean; onCompact: () => void }) {
  const window = usage?.window ?? null;
  // The size of the latest request is about what the next one starts from.
  const used = usage?.last.total ?? 0;
  const fresh = Math.max(0, (usage?.last.input ?? 0) - (usage?.last.cached ?? 0));
  const rows = [
    { key: 'input', label: 'Input (new)', value: fresh, color: 'bg-blue-500' },
    { key: 'cached', label: 'Cached input', value: usage?.last.cached ?? 0, color: 'bg-emerald-500' },
    { key: 'output', label: 'Output', value: usage?.last.output ?? 0, color: 'bg-amber-500' },
    ...((usage?.last.reasoning ?? 0) > 0 ? [{ key: 'reasoning', label: 'Reasoning', value: usage!.last.reasoning, color: 'bg-violet-500' }] : []),
  ];
  const free = window ? Math.max(0, window - used) : null;
  const percent = window ? Math.min(100, Math.round((used / window) * 100)) : null;
  const share = (value: number) => (window ? `${((value / window) * 100).toFixed(1)}%` : '');

  return (
    <Section title="Context">
      {usage ? (
        <>
          <div className="flex items-baseline justify-between text-sm">
            <span className="font-medium">{percent !== null ? `${percent}% used` : `${formatTokens(used)} tokens`}</span>
            <span className="text-muted-foreground">{window ? `${formatTokens(used)} / ${formatTokens(window)}` : formatTokens(used)}</span>
          </div>
          <div
            className="flex h-1.5 overflow-hidden rounded-full bg-muted"
            role="progressbar"
            aria-label="Context usage"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={percent ?? undefined}
          >
            {window &&
              rows.map(row => <div key={row.key} className={row.color} style={{ width: `${Math.min(100, (row.value / window) * 100)}%` }} />)}
          </div>
          {usage.stale && (
            <p className="text-xs text-muted-foreground">Compacted. The figures below are from before; they update after the next message.</p>
          )}
          <ul className={`mt-1 flex flex-col gap-1 text-sm ${usage.stale ? 'opacity-50' : ''}`}>
            {rows.map(row => (
              <li key={row.key} className="flex items-center gap-2">
                <span className={`size-2.5 shrink-0 rounded-[3px] ${row.color}`} aria-hidden="true" />
                <span className="min-w-0 flex-1 truncate">{row.label}</span>
                <span className="tabular-nums text-muted-foreground">{formatTokens(row.value)}</span>
                <span className="w-12 text-right tabular-nums text-muted-foreground">{share(row.value)}</span>
              </li>
            ))}
            {free !== null && (
              <li className="flex items-center gap-2">
                <span className="size-2.5 shrink-0 rounded-[3px] border" aria-hidden="true" />
                <span className="min-w-0 flex-1 truncate">Free space</span>
                <span className="tabular-nums text-muted-foreground">{formatTokens(free)}</span>
                <span className="w-12 text-right tabular-nums text-muted-foreground">{share(free)}</span>
              </li>
            )}
          </ul>
          <button
            type="button"
            onClick={onCompact}
            disabled={running || compacting}
            className="mt-2 w-fit self-end rounded-md border px-3 py-1.5 text-sm hover:bg-muted disabled:cursor-not-allowed disabled:opacity-50"
          >
            {compacting ? 'Compacting…' : running ? 'Busy…' : 'Compact session'}
          </button>
        </>
      ) : (
        <p className="text-sm text-muted-foreground">No data yet (shown after the first model call)</p>
      )}
    </Section>
  );
}


/** What the model has been thinking in the latest turn, streamed as it comes in. */
function ThoughtsBox({ threadId }: { threadId: string | null }) {
  const engine = useCodex();
  const messages = threadId ? (engine.messages[threadId] ?? []) : [];
  const last = [...messages].reverse().find(message => message.role === 'assistant');
  const thoughts = (last?.segments ?? []).flatMap(s => (s.kind === 'thinking' && (s.text || s.running) ? [s] : []));
  const thinking = !!last?.running && thoughts.some(t => t.running);
  const viewport = useRef<HTMLDivElement>(null);
  const latest = thoughts.at(-1)?.text.length ?? 0;
  useEffect(() => {
    // Follow the newest thought, inside this box only.
    const el = viewport.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [thoughts.length, latest]);
  return (
    <Section title={thinking ? 'Thinking…' : `Thoughts${thoughts.length ? ` · ${thoughts.length}` : ''}`}>
      {thoughts.length === 0 ? (
        <p className="flex items-center gap-2 text-sm text-muted-foreground">
          <BrainIcon className="size-4 shrink-0" aria-hidden="true" />
          No thoughts in this turn yet
        </p>
      ) : (
        <ScrollArea viewportRef={viewport} viewportProps={{ className: 'max-h-96' }}>
          <div className="flex flex-col gap-2 pr-2.5 text-xs text-muted-foreground">
            {thoughts.map(t => (
              <div key={t.id} className="border-l pl-2">
                {t.text ? <Markdown>{t.text}</Markdown> : <span className="animate-pulse">…</span>}
              </div>
            ))}
          </div>
        </ScrollArea>
      )}
    </Section>
  );
}

interface SkillText { name: string; path: string; content: string; editable: boolean }
interface LessonFile { path: string; items: string[] }

/** A clickable row in the side panel's lists. */
const ITEM_ROW = 'flex w-full min-w-0 gap-2 rounded px-1 -mx-1 py-0.5 text-left text-sm hover:bg-muted';

/** The lessons every session in this project reads: this project's and this computer's. Click one to edit it. */
function LessonsBox({ project, running }: { project: Project | null; running: boolean }) {
  const [files, setFiles] = useState<{ project?: LessonFile | null; machine?: LessonFile } | null>(null);
  const [version, setVersion] = useState(0);
  const [editing, setEditing] = useState<{ path: string; lesson: string; scope: string } | null>(null);
  const path = project?.path || '';
  useEffect(() => {
    let live = true;
    invoke<{ project: LessonFile | null; machine: LessonFile }>('lessons_list', { project: path || null }).then(
      view => live && setFiles(view),
      () => live && setFiles(null),
    );
    return () => {
      live = false;
    };
    // A turn may save a lesson: read again when it ends.
  }, [path, version, running]);
  const rows = [
    ...(files?.project?.items ?? []).map(lesson => ({ lesson, scope: 'project', path: files!.project!.path })),
    ...(files?.machine?.items ?? []).map(lesson => ({ lesson, scope: 'เครื่องนี้', path: files!.machine!.path })),
  ];
  return (
    <Section title={`Lessons${rows.length ? ` · ${rows.length}` : ''}`}>
      {rows.length === 0 ? (
        <p className="text-sm text-muted-foreground">No lessons yet</p>
      ) : (
        <ul className="flex flex-col">
          {rows.map(row => (
            <li key={`${row.path}:${row.lesson}`}>
              <button type="button" onClick={() => setEditing(row)} className={ITEM_ROW} title={row.lesson}>
                <GraduationCapIcon className="mt-0.5 size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
                <span className="line-clamp-2 min-w-0 flex-1 text-xs">{row.lesson}</span>
                <span className="shrink-0 text-[10px] text-muted-foreground">{row.scope}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
      {editing && (
        <EditTextDialog
          title="Edit lesson"
          description={`${editing.scope} · ${editing.path}`}
          initial={editing.lesson}
          rows={4}
          onSave={text => invoke('lesson_update', { path: editing.path, old: editing.lesson, new: text.replace(/\s*\n\s*/g, ' ') }).then(() => setVersion(v => v + 1))}
          onDelete={() => invoke('lesson_remove', { path: editing.path, lesson: editing.lesson }).then(() => setVersion(v => v + 1))}
          onClose={() => setEditing(null)}
        />
      )}
    </Section>
  );
}

/** The skills this project can use (its own, the user's, and shared .claude / .agents ones), with a way to add one. */
function SkillsBox({ project }: { project: Project | null }) {
  const engine = useCodex();
  const [skills, setSkills] = useState<SlashCommand[]>([]);
  const [adding, setAdding] = useState(false);
  const [version, setVersion] = useState(0);
  const [editing, setEditing] = useState<SkillText | null>(null);
  const path = project?.path || '';
  async function openSkill(name: string) {
    try {
      setEditing(await invoke<SkillText>('skill_read', { project: path, name }));
    } catch (error) {
      codex.report(error);
    }
  }
  useEffect(() => {
    if (!path || engine.status !== 'ready') {
      setSkills([]);
      return;
    }
    let live = true;
    codex.commands(path).then(
      list => live && setSkills(list.filter(c => c.kind === 'skill')),
      () => live && setSkills([]),
    );
    return () => {
      live = false;
    };
  }, [path, engine.status, version]);
  return (
    <Section title={`Skills${skills.length ? ` · ${skills.length}` : ''}`}>
      {skills.length === 0 ? (
        <p className="text-sm text-muted-foreground">No skills yet</p>
      ) : (
        <ul className="flex flex-col">
          {skills.map(skill => (
            <li key={skill.name}>
              <button
                type="button"
                onClick={() => void openSkill(skill.name)}
                className={`${ITEM_ROW} items-baseline`}
                title={skill.description}
              >
                <SparklesIcon className="size-3.5 shrink-0 self-center text-muted-foreground" aria-hidden="true" />
                <span className="shrink-0 font-mono">/{skill.name}</span>
                <span className="min-w-0 truncate text-xs text-muted-foreground">{skill.description}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
      {project && (
        <button
          type="button"
          onClick={() => setAdding(true)}
          className="mt-1 flex w-fit items-center gap-1 rounded-md border px-2 py-1 text-xs hover:bg-muted"
        >
          <PlusIcon className="size-3.5" aria-hidden="true" />
          Add skill
        </button>
      )}
      {adding && project && (
        <SaveSkillDialog
          draft={{ name: '', description: '', body: '' }}
          title="Add skill"
          subtitle="เขียนชื่อ คำอธิบาย และขั้นตอนของ skill แล้วเลือกว่าจะเก็บไว้ใน project นี้หรือใช้ได้ทุก project"
          projectName={project.name}
          projectPath={project.path || null}
          onClose={() => {
            setAdding(false);
            setVersion(v => v + 1);
          }}
        />
      )}
      {editing && (
        <EditTextDialog
          title={`/${editing.name}`}
          description={editing.editable ? editing.path : `${editing.path} · อ่านอย่างเดียว`}
          initial={editing.content}
          readOnly={!editing.editable}
          rows={18}
          mono
          onSave={text => invoke('skill_write', { project: path, name: editing.name, content: text }).then(() => setVersion(v => v + 1))}
          onClose={() => setEditing(null)}
        />
      )}
    </Section>
  );
}

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-1.5 border-b px-4 py-3 last:border-b-0">
      <h3 className="text-xs font-medium text-muted-foreground">{title}</h3>
      {children}
    </section>
  );
}


function Row({ icon: Icon, children, trailing, tone }: { icon: LucideIcon; children: ReactNode; trailing?: ReactNode; tone?: string }) {
  return (
    <div className={`flex min-w-0 items-center gap-2 py-0.5 text-sm ${tone ?? ''}`}>
      <Icon className={`size-4 shrink-0 ${tone ?? 'text-muted-foreground'}`} aria-hidden="true" />
      <span className="min-w-0 flex-1 truncate">{children}</span>
      {trailing}
    </div>
  );
}

function TaskState({ state }: { state: SandboxRunData['state'] }) {
  if (state === 'running') {
    return (
      <span
        className="size-2 shrink-0 animate-pulse rounded-full bg-blue-500 motion-reduce:animate-none"
        role="img"
        aria-label="Running"
      />
    );
  }
  if (state === 'error') return <XIcon className="size-3.5 shrink-0 text-destructive" aria-label="Failed" />;
  return <CheckIcon className="size-3.5 shrink-0 text-muted-foreground" aria-label="Finished" />;
}

// Counts the lines a unified diff adds and removes, ignoring the `+++` / `---` file headers.
function countChanges(files: NonNullable<SandboxRunData['files']>) {
  const lines = files.flatMap(file => file.diff.split('\n'));
  return {
    added: lines.filter(line => line.startsWith('+') && !line.startsWith('+++')).length,
    removed: lines.filter(line => line.startsWith('-') && !line.startsWith('---')).length,
  };
}

interface SessionOverviewProps {
  project: Project | null;
  /** The open chat and whether it is working, to read what it changed in the project folder. */
  threadId?: string | null;
  running?: boolean;
  /** Commands the active session has run, shown as background tasks. */
  runs: SandboxRunData[];
}

export function SessionOverview({
  project,
  runs,
  threadId = null,
  running: chatRunning = false,
}: SessionOverviewProps) {
  const files = runs.flatMap(run => run.files || []);
  // Counted from the project folder itself: the agent writes files through the shell, so there are no
  // edit records to add up. Falls back to the edits the chat reported (browser preview).
  const folder = useChanges(threadId, chatRunning);
  const reported = countChanges(files);
  const added = folder.files ? folder.added : reported.added;
  const removed = folder.files ? folder.removed : reported.removed;
  const running = runs.filter(run => run.state === 'running');
  const finished = runs.length - running.length;

  return (
    <ScrollArea className="h-full">
      <Section title="Environment">
        <Row icon={LaptopIcon}>This computer</Row>
        {project ? (
          <Row icon={FolderIcon}>
            {project.name}
            {project.path && <span className="text-muted-foreground"> · {project.path}</span>}
          </Row>
        ) : (
          <p className="text-sm text-muted-foreground">ยังไม่ได้เลือก project</p>
        )}
      </Section>

      <ContextBox threadId={threadId} running={chatRunning} />

      <ThoughtsBox threadId={threadId} />

      <Section title="Changes">
        <span className="text-sm">
          <span className="text-green-600 dark:text-green-400">+{added}</span>{' '}
          <span className="text-destructive">−{removed}</span>
        </span>
      </Section>

      <SkillsBox project={project} />

      <LessonsBox project={project} running={chatRunning} />

      <Section title="Background tasks">
        {runs.length === 0 && <p className="text-sm text-muted-foreground">ยังไม่มีงานที่รัน</p>}
        {running.map(run => (
          <Row key={run.id} icon={TerminalIcon} trailing={<TaskState state={run.state} />}>
            {run.title}
          </Row>
        ))}
        {finished > 0 && <Row icon={CheckIcon}>{finished} finished</Row>}
      </Section>
    </ScrollArea>
  );
}
