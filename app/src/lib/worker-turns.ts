// What a session on a worker shows, built from the `worker-link` notices the app's backend emits. Plain values in
// and out (no Tauri, no React), so it is tested with Node alone.

/** One thing the worker or ant-queen said about a session (see `worker_link::commands::notice`). */
export type WorkerNotice =
  | { session: string; kind: 'event'; body: { method?: string; params?: Record<string, any> } }
  | { session: string; kind: 'question'; body: { id: string | number; method?: string; params?: Record<string, any> } }
  | { session: string; kind: 'ended'; reason: string }
  | { session: string; kind: 'refused'; message: string };

/** An item of a turn as Codex reports it (the fields the page reads). */
export interface WorkerItem {
  id: string;
  type: string;
  status?: string;
  text?: string;
  command?: string;
  aggregatedOutput?: string;
  exitCode?: number | null;
}

/** A question Codex waits on: approve a command or a change, or answer in words. */
export interface WorkerQuestion {
  /** Codex's own id for it, sent back with the answer. */
  id: string | number;
  kind: 'command' | 'files' | 'question';
  text: string;
  options: { label: string; description?: string }[];
  state: 'requested' | 'approved' | 'denied' | 'resolved';
}

export interface WorkerTurn {
  /** The person's message. */
  prompt: string;
  id?: string;
  status: 'starting' | 'inProgress' | 'completed' | 'interrupted' | 'failed';
  items: WorkerItem[];
  questions: WorkerQuestion[];
  error?: string;
}

export interface WorkerSessionView {
  turns: WorkerTurn[];
  /** Why the session is over, once it is. */
  ended?: string;
  /** The worker lost its link to ant-queen; the session waits for it to return. */
  offline: boolean;
  /** Something ant-queen refused, shown until the next turn. */
  notice?: string;
}

export const emptySession = (): WorkerSessionView => ({ turns: [], offline: false });

const isRunning = (turn: WorkerTurn | undefined) => turn?.status === 'starting' || turn?.status === 'inProgress';

/** True while the last turn runs: the page offers Stop instead of Send. */
export const running = (view: WorkerSessionView) => isRunning(view.turns[view.turns.length - 1]);

/** The person sent a message: a new turn waits for the worker. */
export function startTurn(view: WorkerSessionView, prompt: string): WorkerSessionView {
  return { ...view, notice: undefined, turns: [...view.turns, { prompt, status: 'starting', items: [], questions: [] }] };
}

/** The turn could not start (the worker or queen refused). */
export function failTurn(view: WorkerSessionView, error: string): WorkerSessionView {
  return mapLast(view, turn => ({ ...turn, status: 'failed', error }));
}

/** The person answered question `id`. */
export function answered(view: WorkerSessionView, id: string | number, approved: boolean): WorkerSessionView {
  return mapLast(view, turn => ({
    ...turn,
    questions: turn.questions.map(q => (q.id === id ? { ...q, state: approved ? 'approved' : 'denied' } : q)),
  }));
}

function mapLast(view: WorkerSessionView, f: (turn: WorkerTurn) => WorkerTurn): WorkerSessionView {
  if (view.turns.length === 0) return view;
  return { ...view, turns: [...view.turns.slice(0, -1), f(view.turns[view.turns.length - 1])] };
}

function upsert(items: WorkerItem[], id: string, f: (item: WorkerItem | undefined) => WorkerItem): WorkerItem[] {
  const index = items.findIndex(item => item.id === id);
  if (index < 0) return [...items, f(undefined)];
  return items.map((item, i) => (i === index ? f(item) : item));
}

/** What one notice changes. Events of the last turn update it; the others are ignored. */
export function applyNotice(view: WorkerSessionView, notice: WorkerNotice): WorkerSessionView {
  switch (notice.kind) {
    case 'ended':
      return mapLast({ ...view, ended: notice.reason }, turn => (isRunning(turn) ? { ...turn, status: 'interrupted' } : turn));
    case 'refused':
      return { ...view, notice: notice.message };
    case 'question': {
      const p = notice.body.params ?? {};
      const kind = notice.body.method === 'item/fileChange/requestApproval' ? 'files' : notice.body.method === 'item/tool/requestUserInput' ? 'question' : 'command';
      const question: WorkerQuestion = {
        id: notice.body.id,
        kind,
        text: p.question || p.command || p.reason || 'The worker asks to go on',
        options: p.options || [],
        state: 'requested',
      };
      return mapLast(view, turn => ({ ...turn, questions: [...turn.questions.filter(q => q.id !== question.id), question] }));
    }
    case 'event':
      return applyEvent(view, notice.body.method ?? '', notice.body.params ?? {});
  }
}

function applyEvent(view: WorkerSessionView, method: string, p: Record<string, any>): WorkerSessionView {
  switch (method) {
    case 'worker/offline':
      return { ...view, offline: true };
    case 'turn/started':
      return mapLast({ ...view, offline: false }, turn => ({ ...turn, id: p.turn?.id ?? turn.id, status: 'inProgress' }));
    case 'item/started':
    case 'item/completed':
      if (!p.item?.id) return view;
      return mapLast(view, turn => ({ ...turn, items: upsert(turn.items, p.item.id, item => ({ ...item, ...p.item })) }));
    case 'item/agentMessage/delta':
      return mapLast(view, turn => ({
        ...turn,
        items: upsert(turn.items, p.itemId, item => ({ id: p.itemId, type: 'agentMessage', ...item, text: (item?.text ?? '') + (p.delta ?? '') })),
      }));
    case 'item/commandExecution/outputDelta':
      return mapLast(view, turn => ({
        ...turn,
        items: upsert(turn.items, p.itemId, item => ({ id: p.itemId, type: 'commandExecution', ...item, aggregatedOutput: ((item?.aggregatedOutput ?? '') + (p.delta ?? '')).slice(-50_000) })),
      }));
    case 'serverRequest/resolved':
      return mapLast(view, turn => ({
        ...turn,
        questions: turn.questions.map(q => (q.id === p.requestId && q.state === 'requested' ? { ...q, state: 'resolved' } : q)),
      }));
    case 'turn/completed':
      return mapLast(view, turn => ({
        ...turn,
        status: p.turn?.status === 'interrupted' || p.turn?.status === 'failed' ? p.turn.status : 'completed',
        error: p.turn?.error?.message ?? turn.error,
        questions: turn.questions.map(q => (q.state === 'requested' ? { ...q, state: 'resolved' } : q)),
      }));
    case 'error':
      if (p.willRetry) return view;
      return mapLast(view, turn => ({ ...turn, status: 'failed', error: p.error?.message ?? 'The turn failed' }));
    default:
      return view;
  }
}
