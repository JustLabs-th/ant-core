import { useEffect, useState } from 'react';
import { ChevronRightIcon, CircleAlertIcon, CircleCheckIcon, CircleStopIcon, Loader2Icon, CopyIcon, CheckIcon, BotIcon } from 'lucide-react';
import antLoading from '@/assets/ant-loading.gif';
import { clock, formatTokens } from '@/components/chat/turn-activity';
import { activityCounts, activitySummary, workStatusLabel } from '@/lib/activity-state';
import { copyText } from '@/lib/clipboard';
import type { TokenBreakdown } from '@/lib/codex';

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
  if (top.length === 0) return 'Subagent work';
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

function StepMark({ status }: { status: WorkStep['status'] }) {
  const label = workStatusLabel(status);
  if (status === 'failed') return <CircleAlertIcon className="size-3.5 shrink-0 text-destructive" aria-label={label} />;
  if (status === 'stopped') return <CircleStopIcon className="size-3.5 shrink-0 text-muted-foreground" aria-label={label} />;
  if (status === 'running') return <Loader2Icon className="size-3.5 shrink-0 animate-spin text-primary motion-reduce:animate-none" aria-label={label} />;
  return <CircleCheckIcon className="size-3.5 shrink-0 text-muted-foreground" aria-label={label} />;
}

function StepRow({ step }: { step: WorkStep }) {
  const [open, setOpen] = useState(false);
  const [copied, setCopied] = useState(false);
  const body = (
    <>
      <StepMark status={step.status} />
      {step.kind === 'agent' && <BotIcon className="size-3.5 shrink-0" aria-hidden="true" />}
      <span className="min-w-0 flex-1 truncate" title={step.label}>{step.label}</span>
      <span className={`shrink-0 text-[10px] ${step.status === 'failed' ? 'text-destructive' : 'text-muted-foreground'}`}>{workStatusLabel(step.status)}</span>
    </>
  );
  return (
    <li className={step.nested ? 'ml-3 border-l pl-2' : ''}>
      {step.detail ? (
        <button type="button" onClick={() => setOpen(value => !value)} aria-expanded={open}
          className="flex w-full min-w-0 items-center gap-2 rounded px-1 py-1 text-left hover:bg-muted/50 focus-visible:outline-2">
          {body}
          <ChevronRightIcon className={`size-3 shrink-0 transition-transform ${open ? 'rotate-90' : ''}`} aria-hidden="true" />
        </button>
      ) : <div className="flex min-w-0 items-center gap-2 px-1 py-1">{body}</div>}
      {open && step.detail && (
        <div className="mt-1 mb-2 overflow-hidden rounded-md border bg-muted/40">
          <div className="flex items-center justify-between border-b px-2 py-1 text-[10px]">
            <span>{step.kind === 'agent' ? 'Agent details' : step.kind === 'run' ? 'Command output' : 'Details'}</span>
            <button type="button" aria-label={copied ? 'Copied output' : 'Copy output'} onClick={async () => setCopied(await copyText(step.detail || ''))} className="flex items-center gap-1 rounded p-1 hover:bg-muted">
              {copied ? <CheckIcon className="size-3" aria-hidden="true" /> : <CopyIcon className="size-3" aria-hidden="true" />}
              {copied ? 'Copied' : 'Copy'}
            </button>
          </div>
          <pre className="max-h-60 overflow-auto p-2 font-mono text-[11px] leading-relaxed whitespace-pre-wrap break-words text-foreground">{step.detail}</pre>
        </div>
      )}
    </li>
  );
}

/** Keep active and problematic groups visible by default, with an explicit user override. */
export function WorkGroup({ steps }: { steps: WorkStep[] }) {
  const [override, setOverride] = useState<boolean | null>(null);
  const counts = activityCounts(steps);
  const open = override ?? (counts.running > 0 || counts.failed > 0 || counts.stopped > 0);
  return (
    <div className="flex min-w-0 flex-col rounded-lg border border-border/60 px-2 py-1 text-sm text-muted-foreground">
      <button type="button" onClick={() => setOverride(!open)} aria-expanded={open}
        className="flex w-full min-w-0 flex-wrap items-center gap-x-2 gap-y-0.5 py-1 text-left hover:text-foreground focus-visible:outline-2">
        <ChevronRightIcon className={`size-3.5 shrink-0 transition-transform ${open ? 'rotate-90' : ''}`} aria-hidden="true" />
        <span className="min-w-0 flex-1 truncate" title={summarize(steps)}>{summarize(steps)}</span>
        <span className={`shrink-0 text-[11px] ${counts.failed ? 'text-destructive' : ''}`}>{activitySummary(counts)}</span>
      </button>
      {open && <ul className="ml-1 border-l pl-2 text-xs">{steps.map(step => <StepRow key={step.id} step={step} />)}</ul>}
    </div>
  );
}

/** The ant walking while the agent works. */
function Ant() {
  return <img src={antLoading} alt="" aria-hidden="true" className="h-5 w-[30px] shrink-0 object-contain" draggable={false} />;
}

/** The one line that says what the agent is doing right now, with the time it has been at it. */
export function LiveLine({ text, startedMs, detail, tokens }: { text: string; startedMs?: number; detail?: string; tokens?: TokenBreakdown }) {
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
      {tokens && tokens.total > 0 && <span className="shrink-0 tabular-nums text-xs" title={`Input: ${formatTokens(tokens.input)} · Output: ${formatTokens(tokens.output)}`}>{formatTokens(tokens.total)} tokens</span>}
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
      {open && <div className="ml-2 max-h-60 overflow-auto whitespace-pre-wrap break-words text-xs leading-relaxed"><p className="mb-1 font-medium">Reported reasoning summary</p>{detail}</div>}
    </div>
  );
}
