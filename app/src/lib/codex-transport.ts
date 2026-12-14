import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { EngineInfo, RpcMessage } from '@/lib/codex';
import { routeNotice } from '@/lib/worker-notice';
import type { WorkerNotice } from '@/lib/worker-turns';

/** What the chat hears from a Codex, unasked. */
export interface EngineListener {
  /** A notification: a turn's progress, a thread's change. */
  event: (message: RpcMessage) => void;
  /** A request that waits on the person: an approval or a question. */
  approval: (message: RpcMessage) => void;
  /** A request the app does not know how to answer. */
  unsupported: (message: RpcMessage) => void;
  /** The connection to this Codex ended, and why when the other end said. */
  disconnected: (reason?: string) => void;
  /** The other end refused something the chat sent. */
  refused: (why: string) => void;
}

/**
 * How the chat reaches one Codex: the one on this computer, or one on a worker through ant-queen
 * (ant-queen `docs/workers-in-drones.md`). The chat client does not know which; it asks and listens through this.
 */
export interface CodexTransport {
  /** The other end has a folder of its own (a worker's), so a thread may start without one. */
  readonly ownFolder: boolean;
  /** Starts Codex, or reaches it again, and says what it is. */
  connect(): Promise<EngineInfo>;
  /** Stops this connection to Codex. */
  disconnect(): Promise<void>;
  /** Sends a request and gives Codex's answer. */
  request<T>(method: string, params?: unknown): Promise<T>;
  /** Answers a request that waited on the person. */
  respond(id: string | number | undefined, decision: string, answer: string | null): Promise<void>;
  /** The requests still waiting on the person. */
  pending(): Promise<RpcMessage[]>;
  /** Starts hearing what Codex says unasked; once per transport. */
  listen(listener: EngineListener): Promise<UnlistenFn[]>;
}

interface Envelope {
  connectionId: number;
  message: RpcMessage;
}

/** The Codex on this computer, through the app's `codex_*` commands and events. */
export function localTransport(): CodexTransport {
  // The connection whose events count: one that was replaced may still have a few in flight.
  let current: number | undefined;
  const mine = (connectionId: number) => connectionId === current;
  return {
    ownFolder: false,
    connect: async () => {
      const info = await invoke<EngineInfo>('codex_connect');
      current = info.connectionId;
      return info;
    },
    disconnect: async () => {
      await invoke('codex_disconnect');
    },
    request: <T>(method: string, params: unknown = {}) => invoke<T>('codex_request', { method, params }),
    respond: async (id, decision, answer) => {
      await invoke('codex_respond', { id, decision, answer });
    },
    pending: () => invoke<RpcMessage[]>('codex_pending'),
    listen: async listener =>
      Promise.all([
        listen<Envelope>('codex-event', e => mine(e.payload.connectionId) && listener.event(e.payload.message)),
        listen<Envelope>('codex-approval', e => mine(e.payload.connectionId) && listener.approval(e.payload.message)),
        listen<Envelope>(
          'codex-unsupported',
          e => mine(e.payload.connectionId) && listener.unsupported(e.payload.message),
        ),
        listen<{ connectionId: number }>(
          'codex-disconnected',
          e => mine(e.payload.connectionId) && listener.disconnected(),
        ),
      ]),
  };
}

/**
 * A Codex on a worker, through a session ant-queen relays (ant-queen `docs/workers-in-drones.md`). The worker starts
 * that Codex for the person under their company's policy, and refuses the methods a session there may not call.
 */
export function workerTransport(worker: string): CodexTransport {
  let session: string | undefined;
  let connections = 0;
  const live = () => {
    if (!session) throw new Error('The session on the worker is not open. Press Reconnect.');
    return session;
  };
  return {
    ownFolder: true,
    connect: async () => {
      const opened = await invoke<{ session: string; server: { userAgent?: string } }>('worker_connect', { worker });
      session = opened.session;
      connections += 1;
      return {
        connectionId: connections,
        engine: 'codex',
        binary: `worker ${worker}`,
        company: true,
        cwd: '',
        server: opened.server,
      };
    },
    disconnect: async () => {
      if (session) await invoke('worker_close', { session });
      session = undefined;
    },
    request: <T>(method: string, params: unknown = {}) =>
      invoke<T>('worker_request', { session: live(), method, params }),
    respond: async (id, decision, answer) => {
      await invoke('worker_answer', { session: live(), id, decision, answer });
    },
    // A worker's questions come back with the session's replay when it is reached again.
    pending: async () => [],
    listen: async listener => [
      await listen<WorkerNotice>('worker-link', e => routeNotice(e.payload, session, listener)),
    ],
  };
}
