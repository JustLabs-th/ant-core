import { useEffect, useState } from 'react';
import { ChevronRightIcon, CircleAlertIcon } from 'lucide-react';
import antLoading from '@/assets/ant-loading.gif';
import { clock } from '@/components/chat/turn-activity';

/** What kind of thing a step did, for the one-line summary ("Read 2 files, ran a command"). */
export type StepKind = 'read' | 'search' | 'edit' | 'run' | 'web' | 'agent' | 'tool';

/** One thing the agent did ("Read src/math.py", "Ran cargo test"). */
export interface WorkStep {
  id: string;
  kind: StepKind;
  label: string;
  status: 'running' | 'done' | 'failed' | 'stopped';
  /** Shown when the step is opened: command output, an error. */
  detail?: string;
  /** Work a subagent did: listed, but not counted in the summary. */
  nested?: boolean;
}

/** A turn as it happened: the agent's words and, between them, what it did. */
export type Segment =
  | { kind: 'text'; id: string; text: string }
  | { kind: 'work'; id: string; steps: WorkStep[] }
  | { kind: 'thinking'; id: string; text: string; running: boolean };

const PHRASES: Record<StepKind, [string, string]> = {
  read: ['read a file', 'read {n} files'],
  search: ['searched', 'searched {n} times'],
  edit: ['edited a file', 'edited {n} files'],
  run: ['ran a command', 'ran {n} commands'],
  web: ['fetched a page', 'fetched {n} pages'],
  agent: ['ran a subagent', 'ran {n} subagents'],
  tool: ['used a tool', 'used {n} tools'],
};
const ORDER: StepKind[] = ['read', 'search', 'edit', 'run', 'web', 'agent', 'tool'];

/** "Read 2 files, ran a command" — or the step itself when there is only one. */
export function summarize(steps: WorkStep[]): string {
  const top = steps.filter(step => !step.nested);
  if (top.length === 1) return top[0].label;
  const counts = new Map<StepKind, number>();
  for (const step of top) counts.set(step.kind, (counts.get(step.kind) ?? 0) + 1);
  const parts = ORDER.filter(kind => counts.has(kind)).map(kind => {
    const n = counts.get(kind)!;
    return (n === 1 ? PHRASES[kind][0] : PHRASES[kind][1]).replace('{n}', String(n));
  });
  const text = parts.join(', ');
  return text.charAt(0).toUpperCase() + text.slice(1);
}

function StepRow({ step }: { step: WorkStep }) {
  const [open, setOpen] = useState(false);
  const mark =
    step.status === 'failed' ? (
      <CircleAlertIcon className="size-3 shrink-0 text-destructive" aria-label="Failed" />
    ) : (
      <span className={`size-1 shrink-0 rounded-full ${step.status === 'running' ? 'bg-orange-500' : 'bg-muted-foreground/60'}`} />
    );
  const body = (
    <>
      {mark}
      <span className="min-w-0 truncate" title={step.label}>
        {step.label}
        {step.status === 'stopped' && ' (stopped)'}
      </span>
    </>
  );
  return (
    <li className={step.nested ? 'pl-4' : ''}>
      {step.detail ? (
        <button
          type="button"
          onClick={() => setOpen(value => !value)}
          aria-expanded={open}
          className="flex w-full min-w-0 items-center gap-2 py-0.5 text-left hover:text-foreground"
        >
          {body}
        </button>
      ) : (
        <div className="flex min-w-0 items-center gap-2 py-0.5">{body}</div>
      )}
      {open && step.detail && (
        <pre className="mt-1 mb-1.5 max-h-60 overflow-auto rounded-md bg-muted/60 p-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap text-foreground">
          {step.detail}
        </pre>
      )}
    </li>
  );
}

/** A run of steps between two pieces of the agent's text, folded into one line. */
export function WorkGroup({ steps }: { steps: WorkStep[] }) {
  const [open, setOpen] = useState(false);
  const failed = steps.some(step => step.status === 'failed');
  return (
    <div className="flex min-w-0 flex-col text-sm text-muted-foreground">
      <button
        type="button"
        onClick={() => setOpen(value => !value)}
        aria-expanded={open}
        className="flex w-fit max-w-full min-w-0 items-center gap-1 py-0.5 hover:text-foreground"
      >
        {failed && <CircleAlertIcon className="mr-0.5 size-3.5 shrink-0 text-destructive" aria-hidden="true" />}
        <span className="min-w-0 truncate">{summarize(steps)}</span>
        <ChevronRightIcon className={`size-3.5 shrink-0 transition-transform ${open ? 'rotate-90' : ''}`} aria-hidden="true" />
      </button>
      {open && (
        <ul className="mt-0.5 ml-1 border-l pl-3 text-xs">
          {steps.map(step => (
            <StepRow key={step.id} step={step} />
          ))}
        </ul>
      )}
    </div>
  );
}

/** The ant walking while the agent works. */
function Ant() {
  return <img src={antLoading} alt="" aria-hidden="true" className="h-5 w-[30px] shrink-0 object-contain" draggable={false} />;
}

/** The one line that says what the agent is doing right now, with the time it has been at it. */
export function LiveLine({ text, startedMs, detail }: { text: string; startedMs?: number; detail?: string }) {
  const [now, setNow] = useState(() => Date.now());
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (startedMs === undefined) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [startedMs]);
  const line = (
    <>
      <Ant />
      <span className="shimmer min-w-0 truncate">{text}</span>
      {startedMs !== undefined && <span className="shrink-0 tabular-nums">{clock(now - startedMs)}</span>}
    </>
  );
  if (!detail) {
    return (
      <div role="status" className="flex min-w-0 items-center gap-2.5 py-0.5 text-sm text-muted-foreground">
        {line}
      </div>
    );
  }
  // While the model thinks, its thoughts fold under this same line.
  return (
    <div role="status" className="flex min-w-0 flex-col gap-1 text-sm text-muted-foreground">
      <button
        type="button"
        aria-expanded={open}
        onClick={() => setOpen(value => !value)}
        className="flex min-w-0 items-center gap-2.5 py-0.5 text-left hover:text-foreground"
      >
        {line}
        <ChevronRightIcon aria-hidden="true" className={`size-4 shrink-0 transition-transform ${open ? 'rotate-90' : ''}`} />
      </button>
      {open && <div className="ml-10 whitespace-pre-wrap text-xs leading-relaxed">{detail}</div>}
    </div>
  );
}
