import type { Segment, StepKind, WorkStep } from '@/components/chat/work-log';
import { commandText } from '@/lib/command-text';

/** The parts of an engine item that say what the agent did. */
export interface StepItem {
  id: string;
  type: string;
  status?: string;
  text?: string;
  /** Reasoning items: what the model thought. */
  summary?: string[];
  command?: string;
  commandActions?: { command?: string }[];
  aggregatedOutput?: string;
  exitCode?: number | null;
  changes?: { path: string; diff: string }[];
  server?: string;
  tool?: string;
  kind?: string;
  agentPath?: string;
  agentThreadId?: string;
  model?: string | null;
  error?: { message: string };
  action?: { type: string; url?: string; query?: string; queries?: string[] };
}

const short = (text: string, max = 80) => {
  const line = text.split('\n')[0].trim();
  return line.length > max ? `${line.slice(0, max - 1)}…` : line;
};
const fileName = (path: string) => path.replace(/\\/g, '/');

/** Built-in tools, by name: what kind of step, how to say it done, and while it runs. */
const TOOLS: Record<string, { kind: StepKind; done: (arg: string) => string; live: (arg: string) => string } | null> = {
  read_file: { kind: 'read', done: a => `Read ${a}`, live: a => `Reading ${a}` },
  glob: { kind: 'search', done: a => `Found files matching ${a}`, live: () => 'Searching for files' },
  grep: { kind: 'search', done: a => `Searched for ${a}`, live: a => `Searching for ${a}` },
  task: { kind: 'agent', done: a => `Subagent: ${a}`, live: a => `Subagent working: ${a}` },
  skill: { kind: 'tool', done: a => `Loaded skill ${a}`, live: a => `Loading skill ${a}` },
  create_skill: { kind: 'edit', done: a => `Saved skill ${a}`, live: a => `Saving skill ${a}` },
  shell_output: { kind: 'run', done: a => `Checked ${a}`, live: a => `Checking ${a}` },
  shell_kill: { kind: 'run', done: a => `Stopped ${a}`, live: a => `Stopping ${a}` },
  web_fetch: { kind: 'web', done: a => `Fetched ${a}`, live: a => `Fetching ${a}` },
  web_search: { kind: 'web', done: a => `Searched the web for ${a}`, live: a => `Searching the web for ${a}` },
  // The plan shows itself; no step for it.
  todo_write: null,
};

/**
 * True for a command that ran and ended with an exit code, whatever the code. Codex reports such a command as
 * `failed` when the code is not 0, but that is a result (`rg` found nothing, a test failed), not an error.
 */
export const endedWithExitCode = (item: Pick<StepItem, 'type' | 'exitCode'>) => item.type === 'commandExecution' && item.exitCode != null;

export function workStatus(item: StepItem, turnActive: boolean): WorkStep['status'] {
  if (item.status === 'inProgress') return turnActive ? 'running' : 'stopped';
  if (item.status === 'failed' && endedWithExitCode(item)) return 'done';
  if (item.status === 'failed' || item.status === 'declined') return 'failed';
  if (item.status === 'interrupted') return 'stopped';
  return 'done';
}

/** "Exit code: 1" for a command that ended with one other than 0; nothing otherwise. */
export const exitNote = (item: Pick<StepItem, 'exitCode'>) =>
  item.exitCode != null && item.exitCode !== 0 ? `Exit code: ${item.exitCode}` : undefined;

/** The step for an item, and what to say while it runs. `null` for items that are not steps. */
export function toStep(item: StepItem, turnActive: boolean): (WorkStep & { live: string }) | null {
  const base = { id: item.id, status: workStatus(item, turnActive) };
  const error = item.error?.message;
  switch (item.type) {
    case 'commandExecution': {
      const cmd = short(commandText(item) || 'a command');
      return { ...base, kind: 'run', label: `Ran ${cmd}`, live: `Running ${cmd}`, detail: [item.aggregatedOutput, exitNote(item), error].filter(Boolean).join('\n') || undefined };
    }
    case 'fileChange': {
      const paths = (item.changes || []).map(change => fileName(change.path));
      const what = paths.length ? paths.join(', ') : 'files';
      const diff = (item.changes || []).map(change => change.diff).filter(Boolean).join('\n\n');
      return { ...base, kind: 'edit', label: `Edited ${what}`, live: `Editing ${what}`, detail: diff || error };
    }
    case 'mcpToolCall': {
      const what = [item.server, item.tool].filter(Boolean).join(': ');
      return { ...base, kind: 'tool', label: `Used ${what}`, live: `Using ${what}`, detail: error };
    }
    case 'webSearch': {
      const what = item.action?.url || item.action?.query || item.action?.queries?.join(', ') || 'the web';
      return { ...base, kind: 'web', label: `Looked up ${short(what)}`, live: `Looking up ${short(what)}`, detail: error };
    }
    case 'subAgentActivity': {
      const agent = item.agentPath || item.agentThreadId || 'subagent';
      const labels: Record<string, string> = {
        started: 'Started',
        interacted: 'Contacted',
        interrupted: 'Interrupted',
        completed: 'Completed',
      };
      const label = labels[item.kind || ''] || 'Subagent activity';
      return { ...base, status: item.kind === 'interrupted' ? 'stopped' : 'done', kind: 'agent', label: `${label} · ${agent}`, live: label, detail: item.model || undefined };
    }
    case 'collabAgentToolCall': {
      const action = item.tool || 'agent tool';
      return { ...base, kind: 'agent', label: `Subagent · ${action}`, live: `Subagent · ${action}`, detail: error };
    }
    case 'dynamicToolCall': {
      let text = (item.tool || '').trim();
      const nested = text.startsWith('↳');
      if (nested) text = text.slice(1).trim();
      const space = text.indexOf(' ');
      const name = space < 0 ? text : text.slice(0, space);
      const arg = short(space < 0 ? '' : text.slice(space + 1));
      const known = TOOLS[name];
      if (known === null) return null;
      if (!known) return { ...base, nested, kind: 'tool', label: `Used ${short(text)}`, live: `Using ${short(text)}`, detail: error };
      return { ...base, nested, kind: known.kind, label: known.done(arg).trim(), live: known.live(arg).trim(), detail: error };
    }
    default:
      return null;
  }
}

/**
 * A turn in the order it happened: the agent's text, and between the pieces of text the steps it took,
 * grouped. Also says what to show on the live line (the running step, in words).
 */
export function segments(items: StepItem[], turnActive: boolean): { segments: Segment[]; live?: string } {
  const out: Segment[] = [];
  let live: string | undefined;
  for (const [index, item] of items.entries()) {
    if (item.type === 'reasoning') {
      const text = (item.summary || []).join('\n\n').trim();
      // Still thinking while it is the newest thing in a running turn.
      const running = turnActive && index === items.length - 1;
      if (text || running) out.push({ kind: 'thinking', id: item.id, text, running });
      if (running) live = 'Thinking';
      continue;
    }
    if (item.type === 'agentMessage') {
      if (item.text?.trim()) out.push({ kind: 'text', id: item.id, text: item.text });
      continue;
    }
    const step = toStep(item, turnActive);
    if (!step) continue;
    if (step.status === 'running') live = step.live;
    const last = out[out.length - 1];
    const { live: _live, ...plain } = step;
    if (plain.status === 'running') plain.label = step.live;
    if (last?.kind === 'work') last.steps.push(plain);
    else out.push({ kind: 'work', id: `w-${item.id}`, steps: [plain] });
  }
  return { segments: out, live };
}
