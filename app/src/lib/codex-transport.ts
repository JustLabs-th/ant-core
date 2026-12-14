import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { EngineInfo, RpcMessage } from '@/lib/codex';

/** What the chat hears from a Codex, unasked. */
export interface EngineListener {
  /** A notification: a turn's progress, a thread's change. */
  event: (message: RpcMessage) => void;
  /** A request that waits on the person: an approval or a question. */
  approval: (message: RpcMessage) => void;
  /** A request the app does not know how to answer. */
  unsupported: (message: RpcMessage) => void;
  /** The connection to this Codex ended. */
  disconnected: () => void;
}

/**
 * How the chat reaches one Codex: the one on this computer, or one on a worker through ant-queen
 * (ant-queen `docs/workers-in-drones.md`). The chat client does not know which; it asks and listens through this.
 */
export interface CodexTransport {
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

