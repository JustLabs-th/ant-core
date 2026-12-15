import { samePath } from '@/lib/workspace';
export { samePath } from '@/lib/workspace';
import { MAX_ATTACHMENT_BYTES } from '@/lib/chat-input';
import { approvalKind, canRememberApproval, expirePendingApprovals } from '@/lib/approval-state';
import { useSyncExternalStore } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import type { UnlistenFn } from '@tauri-apps/api/event';
import { localTransport, type CodexTransport } from '@/lib/codex-transport';
import type { Message } from '@/components/chat/chat-view';
import type { ConfirmationRequest } from '@/components/chat/confirmation';
import type { PlanData } from '@/components/chat/plan';
import { exitNote, segments, workStatus } from '@/lib/steps';
import { runStateFromWork } from '@/lib/activity-state';
import { commandText, turnOf } from '@/lib/command-text';
import { mergeThreads } from '@/lib/threads';
import type { ModelInfo, Effort } from '@/lib/models';
import { normalizeCatalog, turnModelOptions } from '@/lib/model-choice';
import { notifyError } from '@/lib/notifications';
import { ProjectionCache } from '@/lib/render-performance';
import { ConnectionEpoch, OperationLocks, nextCursor, canFinishTurn, acceptedTurn } from '@/lib/session-reliability';

export interface EngineInfo { connectionId: number; engine?: 'codex'; binary: string; company?: boolean; cwd: string; server: { userAgent?: string } }
export interface McpServer {
  name: string;
  /** notStarted, starting, connected, authenticationRequired, failed, cancelled or disabled. */
  status: string;
  /** unknown, unsupported, notLoggedIn, bearerToken or oAuth. */
  auth: string;
  origin?: string;
  toolCount: number;
  error?: string;
}
interface RawMcpServer { name: string; runtimeStatus?: string | null; authStatus: string; httpOrigin?: string | null; tools?: Record<string, unknown>; toolsError?: string | null }
/** What happened when the turn's changes were saved to the company Git server. */
export interface PublishNote { status: 'saved' | 'open' | 'skipped' | 'error'; message: string; url?: string }
export interface Connector { id: string; name: string; description?: string; logoUrl?: string; connected: boolean; enabled: boolean }
interface RawApp { id: string; name: string; description?: string | null; logoUrl?: string | null; isAccessible: boolean; isEnabled: boolean }
export interface CodexThread { id: string; name?: string | null; preview: string; cwd: string; companyPolicyNotice?: string; updatedAt?: number; turns?: WireTurn[] }
/** An answer to an approval card. */
export type Decision = 'approve' | 'always' | 'deny';

/** Something `/name` runs: an app command or a skill. */
export interface SlashCommand {
  name: string;
  description: string;
  kind: 'app' | 'command' | 'skill';
  /** Shown after the name. */
  args?: string;
  /** A skill's SKILL.md, sent with a message that names the skill. */
  path?: string;
}
interface Input { type: string; text?: string; url?: string; path?: string; name?: string }
interface Item {
  id: string; type: string; text?: string; content?: Input[]; summary?: string[];
  command?: string; commandActions?: { command?: string }[]; aggregatedOutput?: string; status?: string; exitCode?: number | null;
  changes?: { path: string; diff: string; kind?: { type?: string; move_path?: string; movePath?: string } }[];
  server?: string; tool?: string; error?: { message: string }; result?: unknown;
  action?: { type: string; url?: string; query?: string; queries?: string[] };
}
interface WireTurn {
  id: string; status: string; items: Item[]; error?: { message: string } | null;
  startedAt?: number | null; completedAt?: number | null; durationMs?: number | null;
}
/** Tokens, as the engine counts them for one model call or a whole thread. */
export interface TokenBreakdown { total: number; input: number; cached: number; output: number; reasoning: number }
interface RawBreakdown { totalTokens?: number; inputTokens?: number; cachedInputTokens?: number; outputTokens?: number; reasoningOutputTokens?: number }
/** What a chat has used so far: all of it (`total`), its latest model call (`last`, about the size of the context) and the model's window. */
export interface ThreadUsage {
  total: TokenBreakdown; last: TokenBreakdown; window: number | null;
  /** The chat was just compacted: `last` is the size before it. The engine reports the new size with the next request. */
  stale?: boolean;
}
interface Turn extends WireTurn {
  plan?: PlanData; approvals?: ConfirmationRequest[]; publish?: PublishNote;
  /** Milliseconds since 1970 when the turn started and ended (the clock of this computer when the engine gives none). */
  startedMs?: number; endedMs?: number;
  /** The thread's token total when this turn began; the turn's own use is the growth since. */
  base?: TokenBreakdown; tokens?: TokenBreakdown;
}

const zero: TokenBreakdown = { total: 0, input: 0, cached: 0, output: 0, reasoning: 0 };
const num = (value: unknown) => (typeof value === 'number' && Number.isFinite(value) ? value : 0);
function breakdown(raw?: RawBreakdown | null): TokenBreakdown {
  return { total: num(raw?.totalTokens), input: num(raw?.inputTokens), cached: num(raw?.cachedInputTokens), output: num(raw?.outputTokens), reasoning: num(raw?.reasoningOutputTokens) };
}
const minus = (a: TokenBreakdown, b: TokenBreakdown): TokenBreakdown => ({
  total: Math.max(0, a.total - b.total), input: Math.max(0, a.input - b.input), cached: Math.max(0, a.cached - b.cached),
  output: Math.max(0, a.output - b.output), reasoning: Math.max(0, a.reasoning - b.reasoning),
});

const TOOL_LABELS: Record<string, string> = {
  'ant-deploy_project': 'Deploying the project',
  'ant-new_nextjs_project': 'Creating the project',
  'ant-upgrade_project': 'Upgrading the project',
  'ant-check_packages': 'Checking packages',
};
function toolLabel(tool?: string) {
  if (!tool) return 'Using a tool';
  if (TOOL_LABELS[tool]) return TOOL_LABELS[tool];
  if (tool.startsWith('Coolify-')) return 'Contacting Coolify';
  if (tool.startsWith('Homarr-')) return 'Updating the dashboard';
  return `Using tool ${tool}`;
}
/** How long a finished turn took: the engine's figure, else from its start and end times (this chat's clock or a loaded turn's). */
// (a compaction turn is timed the same way)
function elapsed(turn: Turn): number | undefined {
  if (typeof turn.durationMs === 'number') return turn.durationMs;
  if (turn.startedMs !== undefined && turn.endedMs !== undefined) return turn.endedMs - turn.startedMs;
  if (typeof turn.startedAt === 'number' && typeof turn.completedAt === 'number') return (turn.completedAt - turn.startedAt) * 1000;
  return undefined;
}

/** What the agent is doing right now, in words, from the newest item of the turn. */
function statusText(turn: Turn): string {
  if (turn.approvals?.some(a => a.state === 'requested')) return 'Waiting for your approval';
  const item = [...turn.items].reverse().find(entry => entry.type !== 'userMessage');
  if (!item) return 'Starting';
  // An item that has finished means the model is thinking about what to do next.
  if (item.status && !isActive(item.status) && item.type !== 'agentMessage' && item.type !== 'reasoning') return 'Thinking';
  // A compaction has no status of its own: it is running until it has a completion time.
  if (item.type === 'contextCompaction') return 'Compacting context';
  switch (item.type) {
    case 'reasoning': return 'Thinking';
    case 'agentMessage': return 'Writing the reply';
    case 'commandExecution': return 'Running a command';
    case 'fileChange': return 'Editing files';
    case 'webSearch': return 'Searching';
    case 'contextCompaction': return 'Compacting context';
    case 'dynamicToolCall':
    case 'mcpToolCall': return toolLabel(item.tool);
    default: return 'Working';
  }
}
export interface RpcMessage {
  id?: string | number; method: string;
  params: {
    threadId?: string; turnId?: string; itemId?: string; delta?: string; summaryIndex?: number;
    item?: Item; turn?: WireTurn; thread?: CodexThread; error?: { message: string }; willRetry?: boolean;
    tokenUsage?: { total?: RawBreakdown; last?: RawBreakdown; modelContextWindow?: number | null };
    explanation?: string; plan?: { step: string; status: string }[];
    command?: string; reason?: string; cwd?: string; kind?: string; requestId?: string | number; remember?: string | null;
    question?: string; options?: { label: string; description?: string }[]; multiSelect?: boolean;
  };
}
interface LiveModel {
  id: string; model: string; displayName: string; isDefault: boolean; provider?: string;
  defaultReasoningEffort?: string; supportedReasoningEfforts?: { reasoningEffort: string }[];
}
interface Snapshot {
  status: 'browser' | 'connecting' | 'ready' | 'error';
  info: EngineInfo | null; error: string; account: string;
  models: ModelInfo[]; defaultModel: string;
  threads: Record<string, CodexThread>; messages: Record<string, Message[]>;
  running: Record<string, string>; loading: Record<string, boolean>;
  /** Tokens each chat has used, from the engine's reports (empty until the first model call). */
  usage: Record<string, ThreadUsage>;
}


const isActive = (status: string) => status === 'inProgress';
const failed = (status?: string) => ['failed', 'declined', 'interrupted'].includes(status || '');

/** Render only model-provided reasoning summaries, never raw reasoning content. */
function renderTurn(turn: Turn): Message[] {
    const users: Message[] = turn.items.filter(item => item.type === 'userMessage').map(item => {
      const content = item.content || [];
      return {
        id: item.id, role: 'user', text: content.find(input => input.type === 'text')?.text || '',
        files: content.slice(1).map(input => input.type === 'text' ? input.text?.match(/^Attached file: (.+)\n/)?.[1] : input.url ? undefined : 'Image').filter((name): name is string => !!name),
        images: content.filter(input => input.type === 'image' && input.url).map(input => input.url!),
      };
    });
    const reasoning = turn.items.filter(item => item.type === 'reasoning');
    const runs = turn.items.filter(item => item.type === 'commandExecution' || item.type === 'fileChange').map(item => ({
      id: item.id,
      title: item.type === 'commandExecution' ? commandText(item) || 'Command' : `File changes: ${(item.changes || []).map(change => change.path).join(', ')}`,
      code: item.type === 'commandExecution' ? commandText(item) : (item.changes || []).map(change => `--- ${change.path}\n${change.diff}`).join('\n\n'),
      output: [item.aggregatedOutput, exitNote(item), item.error?.message].filter(Boolean).join('\n') || undefined,
      state: runStateFromWork(workStatus(item, isActive(turn.status))),
      collapsed: true,
      files: item.type === 'fileChange' ? item.changes : undefined,
    }));
    const steps = turn.items.filter(item => ['mcpToolCall', 'webSearch', 'dynamicToolCall', 'collabAgentToolCall'].includes(item.type)).map(item => ({
      id: item.id,
      title: item.type === 'webSearch' ? `Web: ${item.action?.query || item.action?.queries?.join(', ') || item.action?.url || 'Search'}` : [item.server, item.tool || item.type].filter(Boolean).join(' / '),
      status: isActive(item.status || '') && isActive(turn.status) ? 'running' as const : failed(item.status) ? 'error' as const : undefined,
      output: item.error?.message,
    }));
    const sources = turn.items.filter(item => item.type === 'webSearch' && item.action?.url).map(item => ({ url: item.action!.url! }));
    const compaction = turn.items.some(item => item.type === 'contextCompaction');
    const assistant: Message = {
      id: `turn:${turn.id}`, role: 'assistant', files: [],
      text: turn.items.filter(item => item.type === 'agentMessage').map(item => item.text || '').filter(Boolean).join('\n\n')
        || (compaction && turn.status === 'completed' ? 'Context compacted.' : ''),
      reasoning: reasoning.length ? { text: reasoning.flatMap(item => item.summary || []).join('\n\n'), running: isActive(turn.status) && !turn.items.some(item => item.type === 'agentMessage') } : undefined,
      // Only the model's own plan (todo_write); what it did shows as steps instead.
      plan: turn.plan,
      ...(() => { const s = segments(turn.items, isActive(turn.status)); return { segments: s.segments, live: s.live }; })(),
      publish: turn.publish,
      running: isActive(turn.status) || undefined,
      // What the agent is doing now, how long this turn has gone on and what it has cost in tokens.
      activity: isActive(turn.status) ? statusText(turn) : undefined,
      startedMs: turn.startedMs,
      elapsedMs: isActive(turn.status) ? undefined : elapsed(turn),
      outcome: isActive(turn.status) ? undefined : turn.status === 'completed' ? 'completed' as const : turn.status === 'interrupted' ? 'interrupted' as const : 'failed' as const,
      tokens: turn.tokens,
      runs: runs.length ? runs : undefined,
      steps: steps.length ? steps : undefined,
      sources: sources.length ? sources : undefined,
      confirmations: turn.approvals,
      errors: turn.error ? [turn.error.message] : undefined,
    };
    const shown = assistant.text || compaction || (assistant.segments?.length ?? 0) > 0 || isActive(turn.status) || turn.plan || turn.error || turn.approvals?.length || assistant.outcome === 'failed' || assistant.outcome === 'interrupted';
    // A compaction has no text of its own: say it happened.
    if (compaction && !assistant.segments?.some(s => s.kind === 'text')) assistant.segments = [...(assistant.segments || []), { kind: 'text', id: `compact-${turn.id}`, text: 'Context compacted.' }];
    return [...users, ...(shown ? [assistant] : [])];
}

const ENGINE_IMAGE_TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'];
const MAX_IMAGE_SIDE = 2048;

function readDataUrl(file: Blob, name: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(new Error(`Could not read ${name}`));
    reader.readAsDataURL(file);
  });
}

/** The engine only decodes PNG, JPEG, GIF and WebP. Anything else the browser can show (AVIF, BMP, SVG,
 *  HEIC on some systems) is redrawn as PNG first, and big images are scaled down. Falls back to the original. */
async function imageUrl(file: File): Promise<string> {
  try {
    const bitmap = await createImageBitmap(file);
    const scale = Math.min(1, MAX_IMAGE_SIDE / Math.max(bitmap.width, bitmap.height));
    const supported = ENGINE_IMAGE_TYPES.includes(file.type);
    if (supported && scale === 1) { bitmap.close(); return readDataUrl(file, file.name); }
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    canvas.getContext('2d')?.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    bitmap.close();
    return canvas.toDataURL('image/png');
  } catch {
    return readDataUrl(file, file.name);
  }
}

async function inputs(text: string, files: File[]): Promise<Input[]> {
  const result: Input[] = [{ type: 'text', text }];
  for (const file of files) {
    if (file.size > MAX_ATTACHMENT_BYTES) throw new Error(`${file.name}: files up to 10 MB are supported`);
    if (file.type.startsWith('image/')) {
      result.push({ type: 'image', url: await imageUrl(file) });
    } else {
      let content: string;
      try { content = new TextDecoder('utf-8', { fatal: true }).decode(await file.arrayBuffer()); }
      catch { throw new Error(`${file.name}: only UTF-8 text files and images are supported`); }
      if (content.includes('\0')) throw new Error(`${file.name}: binary files are not supported`);
      result.push({ type: 'text', text: `Attached file: ${file.name}\n\n${content}` });
    }
  }
  return result;
}

/** The chat's side of one Codex, which it reaches through `transport`. */
export class CodexClient {
  constructor(private readonly transport: CodexTransport) {}

  private snapshot: Snapshot = { status: isTauri() ? 'connecting' : 'browser', info: null, error: '', account: '', models: [], defaultModel: '', threads: {}, messages: {}, running: {}, loading: {}, usage: {} };
  private listeners = new Set<() => void>();
  private unlisten: UnlistenFn[] = [];
  private connecting: Promise<EngineInfo> | null = null;
  private restarting: Promise<EngineInfo> | null = null;
  private epoch = new ConnectionEpoch();
  private sends = new OperationLocks();
  /** Chats from another provider: shown for reading, with the reason they cannot be continued. */
  private readOnly = new Map<string, string>();
  private turns = new Map<string, Turn[]>();
  private loaded = new Set<string>();
  private resuming = new Map<string, Promise<void>>();
  private starting = new Map<string, Promise<{ turn: WireTurn }>>();
  private buffered = new Map<string, RpcMessage[]>();
  private approvals = new Map<string, RpcMessage>();
  private responding = new Map<string, RpcMessage>();
  private approvalGeneration = 0;
  private dirty = new Set<string>();
  private renderedTurns = new ProjectionCache<Turn, Message>(renderTurn);
  private flushTimer: ReturnType<typeof setTimeout> | null = null;

  subscribe = (listener: () => void) => { this.listeners.add(listener); return () => { this.listeners.delete(listener); }; };
  getSnapshot = () => this.snapshot;
  private update(change: Partial<Snapshot>) {
    if (change.error && change.error !== this.snapshot.error) notifyError(this.transport.ownFolder ? 'Remote engine' : 'Local engine', change.error, change.status === 'error' ? 'connection' : undefined);
    this.snapshot = { ...this.snapshot, ...change };
    this.listeners.forEach(listener => listener());
  }
  report = (error: unknown) => this.update({ error: String(error) });
  clearError = () => this.update({ error: '' });

  private publish(threadId: string) {
    this.dirty.add(threadId);
    if (this.flushTimer) return;
    this.flushTimer = setTimeout(() => {
      this.flushTimer = null;
      const messages = { ...this.snapshot.messages };
      for (const id of this.dirty) {
        const turns = this.turns.get(id);
        if (turns) messages[id] = this.renderedTurns.project(turns);
      }
      this.dirty.clear();
      this.update({ messages });
    }, 16);
  }
  private turn(threadId: string, turnId: string): Turn {
    const turns = this.turns.get(threadId) || [];
    let turn = turns.find(item => item.id === turnId);
    if (!turn) { turn = { id: turnId, status: 'inProgress', items: [] }; turns.push(turn); }
    this.turns.set(threadId, turns);
    // Every caller receives a mutable turn; invalidate before the caller modifies it.
    this.renderedTurns.invalidate(turn);
    return turn;
  }
  private finishRunning(threadId: string, turnId: string) {
    if (canFinishTurn(this.snapshot.running[threadId], turnId)) this.running(threadId, null);
  }
  private running(threadId: string, turnId: string | null) {
    const running = { ...this.snapshot.running };
    if (turnId) running[threadId] = turnId;
    else delete running[threadId];
    this.update({ running });
  }
  private event = (message: RpcMessage) => {
    const p = message.params || {};
    if (message.method === 'thread/started' && p.thread) {
      this.update({ threads: mergeThreads(this.snapshot.threads, [p.thread]) });
      return;
    }
    const threadId = p.threadId;
    if (!threadId) return;
    const buffer = this.buffered.get(threadId);
    if (buffer) { buffer.push(message); return; }
    const turnId = turnOf(p, this.snapshot.running[threadId]);
    if (!turnId) return;
    const turn = this.turn(threadId, turnId);
    switch (message.method) {
      case 'turn/started':
        turn.status = 'inProgress';
        // The engine's clock when it gives one (seconds), else this computer's.
        turn.startedMs = typeof p.turn?.startedAt === 'number' ? p.turn.startedAt * 1000 : turn.startedMs ?? Date.now();
        turn.base ??= this.snapshot.usage[threadId]?.total;
        this.running(threadId, turnId);
        break;
      case 'thread/tokenUsage/updated': {
        if (!p.tokenUsage) return;
        const total = breakdown(p.tokenUsage.total);
        const last = breakdown(p.tokenUsage.last);
        const window = typeof p.tokenUsage.modelContextWindow === 'number' && p.tokenUsage.modelContextWindow > 0 ? p.tokenUsage.modelContextWindow : null;
        this.update({ usage: { ...this.snapshot.usage, [threadId]: { total, last, window } } });
        // First report of a turn whose start we did not see: what came before it is the total minus its latest call.
        turn.base ??= minus(total, last);
        turn.tokens = minus(total, turn.base ?? zero);
        break;
      }
      case 'item/started':
      case 'item/completed':
        if (p.item) {
          const index = turn.items.findIndex(item => item.id === p.item!.id);
          if (index < 0) turn.items.push(p.item);
          else turn.items[index] = { ...turn.items[index], ...p.item };
        }
        break;
      case 'item/agentMessage/delta': {
        let item = turn.items.find(item => item.id === p.itemId);
        if (!item) { item = { id: p.itemId!, type: 'agentMessage', text: '' }; turn.items.push(item); }
        item.text = (item.text || '') + (p.delta || '');
        break;
      }
      case 'item/commandExecution/outputDelta': {
        const item = turn.items.find(item => item.id === p.itemId);
        if (item) item.aggregatedOutput = ((item.aggregatedOutput || '') + (p.delta || '')).slice(-200_000);
        break;
      }
      case 'item/reasoning/summaryTextDelta': {
        let item = turn.items.find(item => item.id === p.itemId);
        if (!item) { item = { id: p.itemId!, type: 'reasoning', summary: [] }; turn.items.push(item); }
        const index = p.summaryIndex || 0;
        item.summary ||= [];
        item.summary[index] = (item.summary[index] || '') + (p.delta || '');
        break;
      }
      case 'turn/plan/updated':
        turn.plan = { title: p.explanation || 'Plan', steps: (p.plan || []).map((step, i) => ({ id: `${turnId}:${i}`, title: step.step, status: step.status === 'completed' ? 'done' : step.status === 'inProgress' ? 'running' : 'pending' })) };
        break;
      case 'turn/completed':
        turn.status = p.turn?.status || 'completed';
        turn.error = p.turn?.error;
        turn.endedMs = typeof p.turn?.completedAt === 'number' ? p.turn.completedAt * 1000 : Date.now();
        turn.startedMs ??= typeof p.turn?.durationMs === 'number' ? turn.endedMs - p.turn.durationMs : undefined;
        if (typeof p.turn?.durationMs === 'number') turn.durationMs = p.turn.durationMs;
        turn.approvals = turn.approvals?.map(a => a.state === 'requested' ? { ...a, state: 'resolved' } : a);
        this.finishRunning(threadId, turnId);
        for (const [key, request] of this.approvals) if (request.params.threadId === threadId && request.params.turnId === turnId) this.approvals.delete(key);
        // A finished compaction leaves the chat's size unknown until the next request reports it.
        if (turn.status === 'completed' && turn.items.some(item => item.type === 'contextCompaction')) {
          const current = this.snapshot.usage[threadId];
          if (current) this.update({ usage: { ...this.snapshot.usage, [threadId]: { ...current, stale: true } } });
        }
        break;
      case 'error':
        if (p.error) { turn.error = p.error; this.report(p.error.message); }
        if (!p.willRetry) { turn.status = 'failed'; turn.endedMs ??= Date.now(); this.finishRunning(threadId, turnId); }
        break;
      case 'serverRequest/resolved': {
        const key = JSON.stringify(p.requestId);
        const pending = this.approvals.get(key);
        if (pending?.params.threadId === threadId && pending.params.turnId === turnId) this.approvals.delete(key);
        turn.approvals = turn.approvals?.map(a => a.id === key && a.state === 'requested' ? { ...a, state: 'resolved' } : a);
        break;
      }
      default: return;
    }
    this.publish(threadId);
  };

  private approval = (message: RpcMessage) => {
    const p = message.params;
    if (message.id == null || !p.threadId || !p.turnId) return;
    const key = JSON.stringify(message.id);
    this.approvals.set(key, message);
    const turn = this.turn(p.threadId, p.turnId);
    const item = turn.items.find(item => item.id === p.itemId);
    if (message.method === 'item/tool/requestUserInput') {
      const question: ConfirmationRequest = { id: key, kind: 'question', command: p.question || 'ant has a question', state: 'requested', options: p.options || [], multiSelect: !!p.multiSelect };
      turn.approvals = [...(turn.approvals || []).filter(a => a.id !== key), question];
      this.running(p.threadId, p.turnId);
      this.publish(p.threadId);
      return;
    }
    const changes = item?.changes?.map(change => `--- ${change.path}\n${change.diff}`).join('\n\n');
    const confirmation: ConfirmationRequest = {
      id: key, command: p.command || item?.command || changes || 'File changes', state: 'requested',
      kind: approvalKind(message.method),
      reason: p.reason, cwd: p.cwd || this.snapshot.threads[p.threadId]?.cwd, remember: p.remember || undefined,
    };
    turn.approvals = [...(turn.approvals || []).filter(a => a.id !== key), confirmation];
    this.running(p.threadId, p.turnId);
    this.publish(p.threadId);
  };

  /** Custom commands and skills that `/name` runs in this folder. */
  commands = async (cwd: string): Promise<SlashCommand[]> => {
    await this.connect();
    return (await this.transport.request<{ data: SlashCommand[] }>('command/list', { cwd })).data;
  };

  /** MCP servers the engine knows, with their connection and sign-in state. */
  mcpServers = async (): Promise<McpServer[]> => {
    await this.connect();
    const servers: McpServer[] = [];
    let cursor: string | undefined;
    do {
      const page = await this.transport.request<{ data: RawMcpServer[]; nextCursor?: string | null }>('mcpServerStatus/list', { cursor, limit: 100, detail: 'toolsAndAuthOnly' });
      servers.push(...page.data.map(server => ({
        name: server.name,
        status: server.runtimeStatus || 'notStarted',
        auth: server.authStatus,
        origin: server.httpOrigin || undefined,
        toolCount: Object.keys(server.tools || {}).length,
        error: server.toolsError || undefined,
      })));
      cursor = page.nextCursor || undefined;
    } while (cursor);
    return servers;
  };

  /** Reloads the MCP configuration so servers added or changed in the engine's config are picked up. */
  reloadMcp = async (): Promise<void> => {
    await this.connect();
    await this.transport.request('config/mcpServer/reload');
  };

  /** Connectors (apps) the engine offers; empty when the account has none. */
  connectors = async (): Promise<Connector[]> => {
    await this.connect();
    const apps: Connector[] = [];
    let cursor: string | undefined;
    do {
      const page = await this.transport.request<{ data: RawApp[]; nextCursor?: string | null }>('app/list', { cursor, limit: 100 });
      apps.push(...page.data.map(app => ({ id: app.id, name: app.name, description: app.description || undefined, logoUrl: app.logoUrl || undefined, connected: app.isAccessible, enabled: app.isEnabled })));
      cursor = page.nextCursor || undefined;
    } while (cursor);
    return apps;
  };

  /** Invalidate locally pending decisions when the transport has ended. */
  private expireApprovals() {
    this.approvalGeneration++;
    this.approvals.clear();
    this.responding.clear();
    for (const [threadId, turns] of this.turns) {
      let changed = false;
      for (const turn of turns) {
        const next = expirePendingApprovals(turn.approvals);
        if (next !== turn.approvals) {
          this.renderedTurns.invalidate(turn);
          turn.approvals = next;
          changed = true;
        }
      }
      if (changed) this.publish(threadId);
    }
  }

  /** A transport boundary invalidates outstanding reads and mutation acknowledgments. */
  private invalidateConnection() {
    this.epoch.advance();
    for (const [threadId, id] of Object.entries(this.snapshot.running)) {
      if (id === 'starting') continue;
      const turn = this.turn(threadId, id);
      if (isActive(turn.status)) {
        turn.status = 'interrupted';
        turn.endedMs ??= Date.now();
        turn.error = { message: 'Connection ended. Final outcome is not confirmed.' };
        this.publish(threadId);
      }
    }
    this.loaded.clear();
    this.resuming.clear();
    this.starting.clear();
    this.buffered.clear();
    this.sends.clear();
    this.expireApprovals();
    this.update({ loading: {}, running: {} });
  }

  /** Coalesce restarts and wait for any existing open to settle before replacing the transport. */
  restart = (): Promise<EngineInfo> => {
    if (this.restarting) return this.restarting;
    const opening = this.connecting;
    this.invalidateConnection();
    this.update({ status: 'connecting', info: null, error: '' });
    const operation = Promise.resolve().then(async () => {
      if (opening) await opening.catch(() => undefined);
      try {
        await this.transport.disconnect();
        this.invalidateConnection();
        this.update({ status: 'connecting', info: null, running: {}, error: '' });
        return await this.open();
      } catch (error) {
        this.update({ status: 'error', error: String(error) });
        throw error;
      }
    }).finally(() => { if (this.restarting === operation) this.restarting = null; });
    this.restarting = operation;
    return operation;
  };

  connect = (): Promise<EngineInfo> => {
    if (this.restarting) return this.restarting;
    if (this.connecting) return this.connecting;
    if (this.snapshot.status === 'ready' && this.snapshot.info) return Promise.resolve(this.snapshot.info);
    const operation = this.open().finally(() => { if (this.connecting === operation) this.connecting = null; });
    this.connecting = operation;
    return operation;
  };
  private async open(): Promise<EngineInfo> {
    if (!isTauri()) throw new Error('ant runs in the Ant Code desktop app only');
    const generation = this.epoch.capture();
    this.update({ status: 'connecting', error: '' });
    try {
      if (!this.unlisten.length) {
        this.unlisten = await this.transport.listen({
          event: this.event,
          approval: this.approval,
          unsupported: message => this.report(`Ant Code does not support ${message.method} yet`),
          disconnected: reason => {
            const why = reason ? `ant disconnected: ${reason}` : 'ant disconnected';
            for (const threadId of Object.keys(this.snapshot.running)) {
              const id = this.snapshot.running[threadId];
              if (id === 'starting') continue; // No real turn ID has been acknowledged yet.
              const turn = this.turn(threadId, id);
              turn.status = 'interrupted'; turn.endedMs ??= Date.now(); turn.error = { message: `${why}. Final outcome is not confirmed.` }; this.publish(threadId);
            }
            this.invalidateConnection();
            this.update({ status: 'error', info: null, running: {}, error: `${why}. Press Reconnect to continue.` });
          },
          refused: why => this.report(why),
        });
      }
      this.epoch.assertCurrent(generation);
      const info = await this.transport.connect();
      this.epoch.assertCurrent(generation);
      this.update({ info });
      const [account, catalog] = await Promise.all([
        this.transport.request<{ account: { email?: string; type?: string } | null }>('account/read', { refreshToken: false }),
        this.catalog(),
      ]);
      this.epoch.assertCurrent(generation);
      const pending = await this.transport.pending();
      this.epoch.assertCurrent(generation);
      pending.forEach(this.approval);
      this.update({ status: 'ready', account: account.account?.email || account.account?.type || 'ant settings', models: catalog.models, defaultModel: catalog.defaultModel });
      return info;
    } catch (error) {
      if (this.epoch.isCurrent(generation)) {
        this.invalidateConnection();
        this.update({ status: 'error', info: null, running: {}, error: String(error) });
        await this.transport.disconnect().catch(() => undefined);
      }
      throw error;
    }
  }

  /** Asks the engine for the model list again. ant-queen's answer changes after a sign-in or when an administrator
   *  edits the person's policies, and the list read at connect time would otherwise stay as it was. */
  refreshModels = async () => {
    if (this.snapshot.status !== 'ready') return;
    const generation = this.epoch.capture();
    try {
      const catalog = await this.catalog();
      this.epoch.assertCurrent(generation);
      this.update({ models: catalog.models, defaultModel: catalog.defaultModel });
    } catch { /* the next refresh tries again */ }
  };

  private async catalog() {
    const data: LiveModel[] = [];
    const seen = new Set<string>();
    const generation = this.epoch.capture();
    let cursor: string | undefined;
    do {
      const page = await this.transport.request<{ data: LiveModel[]; nextCursor?: string | null }>('model/list', { cursor, limit: 100 });
      this.epoch.assertCurrent(generation);
      data.push(...page.data); cursor = nextCursor(page.nextCursor, seen);
    } while (cursor);
    return normalizeCatalog(data);
  }

  /** Lists the threads in `path`; on a worker, an empty path lists all of the person's threads there. */
  loadProject = async (path: string) => {
    if (!path && !this.transport.ownFolder) return;
    await this.connect();
    const listed: CodexThread[] = [];
    const seen = new Set<string>();
    const generation = this.epoch.capture();
    let cursor: string | undefined;
    do {
      const page = await this.transport.request<{ data: CodexThread[]; nextCursor?: string | null }>('thread/list', { ...(path ? { cwd: path } : {}), limit: 100, cursor, sortKey: 'updated_at' });
      this.epoch.assertCurrent(generation);
      listed.push(...page.data);
      cursor = nextCursor(page.nextCursor, seen);
    } while (cursor);
    // Merge with threads created while the history request was in flight.
    this.update({ threads: mergeThreads(this.snapshot.threads, listed) });
  };

  /** Starts a thread in `path`; on a worker, an empty path is the worker's own folder. */
  start = async (path: string, prompt = '') => {
    if (!path && !this.transport.ownFolder) throw new Error('Choose a project folder before starting a session');
    await this.connect();
    const generation = this.epoch.capture();
    // The sandbox and approvals are the company's, set by the app for every thread.
    const result = await this.transport.request<{ thread: CodexThread }>('thread/start', {
      ...(path ? { cwd: path } : {}), ...(prompt ? { developerInstructions: prompt } : {}),
    });
    this.epoch.assertCurrent(generation);
    if (path && !samePath(result.thread.cwd, path)) throw new Error(`ant opened ${result.thread.cwd}, which does not match ${path}; the message was not sent`);
    this.loaded.add(result.thread.id);
    this.turns.set(result.thread.id, []);
    this.update({ threads: { ...this.snapshot.threads, [result.thread.id]: result.thread } });
    return result.thread;
  };

  resume = (threadId: string): Promise<void> => {
    const existing = this.resuming.get(threadId);
    if (existing) return existing;
    const result = this.resumeThread(threadId).finally(() => { if (this.resuming.get(threadId) === result) this.resuming.delete(threadId); });
    this.resuming.set(threadId, result);
    return result;
  };
  private async resumeThread(threadId: string) {
    await this.connect();
    if (this.loaded.has(threadId)) return;
    if (this.buffered.has(threadId)) return;
    const generation = this.epoch.capture();
    this.buffered.set(threadId, []);
    this.update({ loading: { ...this.snapshot.loading, [threadId]: true } });
    try {
      let thread: CodexThread;
      try {
        thread = (await this.transport.request<{ thread: CodexThread }>('thread/resume', { threadId })).thread;
        this.epoch.assertCurrent(generation);
        this.readOnly.delete(threadId);
      } catch (error) {
        // A chat made under another provider (OpenAI vs the company gateway) cannot be continued
        // here, but its history can still be read.
        this.epoch.assertCurrent(generation);
        const message = String(error);
        if (!/modelProviderMismatch|current provider/.test(message)) throw error;
        thread = (await this.transport.request<{ thread: CodexThread }>('thread/read', { threadId, includeTurns: true })).thread;
        this.epoch.assertCurrent(generation);
        this.readOnly.set(threadId, message.match(/This chat uses [^,]+/)?.[0] || 'This chat uses another provider');
        this.turns.set(threadId, (thread.turns || []).map(turn => ({ ...turn, items: turn.items || [] })));
        this.update({ threads: mergeThreads(this.snapshot.threads, [thread]) });
        this.publish(threadId);
        return;
      }
      this.turns.set(threadId, (thread.turns || []).map(turn => ({ ...turn, items: turn.items || [] })));
      this.update({ threads: { ...this.snapshot.threads, [threadId]: thread } });
      const live = thread.turns?.find(turn => isActive(turn.status));
      this.running(threadId, live?.id || null);
      const queued = this.buffered.get(threadId) || [];
      this.buffered.delete(threadId);
      queued.forEach(this.event);
      const pending = await this.transport.pending();
      this.epoch.assertCurrent(generation);
      pending.filter(request => request.params.threadId === threadId).forEach(this.approval);
      this.loaded.add(threadId);
      this.publish(threadId);
    } finally {
      if (this.epoch.isCurrent(generation)) {
        this.buffered.delete(threadId);
        this.update({ loading: { ...this.snapshot.loading, [threadId]: false } });
      }
    }
  };

  /** Sends a message; `skill` is the skill a `/name` at its start picked, sent along so Codex loads it. */
  send = async (threadId: string, text: string, files: File[], model: string, effort: Effort | undefined, skill?: { name: string; path: string }) => {
    // Acquire before the first await (including image/file preparation).
    const lock = this.sends.acquire(threadId);
    const generation = this.epoch.capture();
    let accepted: Promise<{ turn: WireTurn }> | undefined;
    try {
      await this.resume(threadId);
      this.epoch.assertCurrent(generation);
      const readOnly = this.readOnly.get(threadId);
      if (readOnly) throw new Error(`${readOnly}, so it cannot continue here. Sign out of the gateway and back in to switch provider, or start a new session to keep going.`);
      if (this.snapshot.running[threadId]) throw new Error('This session is still running');
      const input = await inputs(text, files);
      this.epoch.assertCurrent(generation);
      if (this.snapshot.status !== 'ready' || this.snapshot.running[threadId]) throw new Error('This session is not ready for a new turn');
      if (skill) input.push({ type: 'skill', name: skill.name, path: skill.path });
      const modelOptions = turnModelOptions(this.snapshot.models, model, effort);
      this.running(threadId, 'starting');
      accepted = this.transport.request<{ turn: WireTurn }>('turn/start', { threadId, input, ...modelOptions });
      this.starting.set(threadId, accepted);
      const result = await accepted;
      this.epoch.assertCurrent(generation);
      // Do not resurrect a completed turn or replace an independently observed turn.
      const observed = this.turns.get(threadId)?.find(turn => turn.id === result.turn.id);
      const running = acceptedTurn(this.snapshot.running[threadId], result.turn.id, observed?.status);
      if (running !== this.snapshot.running[threadId]) this.running(threadId, running ?? null);
      const thread = this.snapshot.threads[threadId];
      if (thread) this.update({ threads: { ...this.snapshot.threads, [threadId]: { ...thread, preview: thread.preview || text.slice(0, 80), updatedAt: Date.now() / 1000 } } });
    } catch (error) {
      if (this.epoch.isCurrent(generation) && accepted) {
        if (this.snapshot.running[threadId] === 'starting') this.running(threadId, null);
        // The RPC may have reached the engine. Force a fresh resume before another send.
        this.loaded.delete(threadId);
        throw new Error(`Turn start was not confirmed. Reload the session before sending again. ${String(error)}`);
      }
      throw error;
    } finally {
      if (accepted && this.starting.get(threadId) === accepted) this.starting.delete(threadId);
      this.sends.release(threadId, lock);
    }
  };

  stop = async (threadId: string) => {
    const generation = this.epoch.capture();
    const starting = this.starting.get(threadId);
    if (starting) await starting;
    this.epoch.assertCurrent(generation);
    const turnId = this.snapshot.running[threadId];
    if (turnId && turnId !== 'starting') await this.transport.request('turn/interrupt', { threadId, turnId });
  };
  respond = async (key: string, decision: Decision, answer?: string, expected?: { threadId: string | null; messageId: string }) => {
    const request = this.approvals.get(key);
    if (!request) throw new Error('This approval request has expired');
    const { threadId, turnId } = request.params;
    if (!threadId || !turnId || (expected && (expected.threadId !== threadId || expected.messageId !== `turn:${turnId}`))) throw new Error('This approval belongs to another session or turn');
    if (decision === 'always' && !canRememberApproval({ kind: approvalKind(request.method), remember: request.params.remember ?? undefined })) throw new Error('Session approval is not available for this request');
    if (this.responding.has(key)) throw new Error('A decision is already being submitted');
    this.responding.set(key, request);
    const generation = this.approvalGeneration;
    const approved = decision !== 'deny';
    try {
      await this.transport.respond(request.id, decision === 'always' ? 'acceptForSession' : approved ? 'accept' : 'decline', answer ?? null);
      if (generation !== this.approvalGeneration) return;
      const current = this.approvals.get(key);
      // A new request may reuse a wire ID after reconnect; never remove it or mark it answered.
      if (current && current !== request) return;
      this.approvals.delete(key);
      const turn = this.turn(threadId, turnId);
      turn.approvals = turn.approvals?.map(a => a.id === key ? { ...a, state: approved ? 'approved' : 'denied', decision, answer } : a);
      this.publish(threadId);
    } finally {
      if (this.responding.get(key) === request) this.responding.delete(key);
    }
  };
  /** Asks the engine to summarise the chat so far, to free room in the model's context. */
  compact = async (threadId: string) => {
    if (this.snapshot.running[threadId]) throw new Error('Wait for the session to finish before compacting its context');
    // The engine can only compact a chat it has loaded.
    await this.resume(threadId);
    const readOnly = this.readOnly.get(threadId);
    if (readOnly) throw new Error(`${readOnly}, so it cannot be compacted here`);
    await this.transport.request('thread/compact/start', { threadId });
  };
  goal = (threadId: string) => this.transport.request<{ goal: { objective: string; status: string } | null }>('thread/goal/get', { threadId });
  setGoal = async (threadId: string, objective: string) => {
    await this.resume(threadId);
    if (this.readOnly.has(threadId)) throw new Error('This session cannot be continued with the current provider.');
    await this.transport.request('thread/goal/set', { threadId, objective, origin: 'user' });
  };
  clearGoal = async (threadId: string) => {
    await this.resume(threadId);
    if (this.readOnly.has(threadId)) throw new Error('This session cannot be continued with the current provider.');
    await this.transport.request('thread/goal/clear', { threadId, origin: 'user' });
  };
  rename = async (threadId: string, name: string) => {
    await this.transport.request('thread/name/set', { threadId, name });
    const thread = this.snapshot.threads[threadId];
    if (thread) this.update({ threads: { ...this.snapshot.threads, [threadId]: { ...thread, name } } });
  };
  archive = async (threadId: string) => {
    if (this.snapshot.running[threadId]) throw new Error('Stop the session before removing it from the list');
    if (this.sends.has(threadId) || this.resuming.has(threadId)) throw new Error('Wait for the pending session operation before removing it');
    const generation = this.epoch.capture();
    await this.transport.request('thread/archive', { threadId });
    this.epoch.assertCurrent(generation);
    const threads = { ...this.snapshot.threads }; delete threads[threadId];
    const messages = { ...this.snapshot.messages }; delete messages[threadId];
    this.turns.delete(threadId); this.loaded.delete(threadId); this.dirty.delete(threadId);
    this.update({ threads, messages });
  };
  dispose = () => { this.unlisten.forEach(fn => fn()); if (this.flushTimer) clearTimeout(this.flushTimer); };
}

/** The Codex on this computer. */
export const codex = new CodexClient(localTransport());
/** The snapshot of any client, for a view that shows a worker's chats as well as this computer's. */
export function useClient(client: CodexClient) { return useSyncExternalStore(client.subscribe, client.getSnapshot); }
export function useCodex() { return useSyncExternalStore(codex.subscribe, codex.getSnapshot); }
if (import.meta.hot) import.meta.hot.dispose(() => codex.dispose());
