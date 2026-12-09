import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';
import type { WorkerNotice } from '@/lib/worker-turns';

/** An ant-worker this person may drive, from ant-queen. */
export interface Worker {
  id: string;
  label: string;
  online: boolean;
}

/** A session open on a worker: one Codex thread there. */
export interface WorkerSession {
  session: string;
  worker: string;
  online: boolean;
  thread: { id: string; cwd?: string };
  server?: { userAgent?: string };
}

export const listWorkers = () => invoke<Worker[]>('worker_list');

/** Opens a session on `worker`; `cwd` is a folder on that machine, else the worker's own. */
export const openWorkerSession = (worker: string, cwd?: string) =>
  invoke<WorkerSession>('worker_open', { worker, cwd: cwd?.trim() || null });

export const sendWorkerTurn = (session: string, text: string) => invoke<{ turn: { id: string } }>('worker_turn', { session, text });

export const interruptWorkerTurn = (session: string, turn: string) => invoke('worker_interrupt', { session, turn });

/** `decision` is what Codex reads: `accept` or `decline`; `answer` is the text for a question. */
export const answerWorker = (session: string, id: string | number, decision: 'accept' | 'decline', answer?: string) =>
  invoke('worker_answer', { session, id, decision, answer: answer ?? null });

export const closeWorkerSession = (session: string) => invoke('worker_close', { session });

/** Everything the worker and ant-queen say about open sessions. */
export const onWorkerNotice = (f: (notice: WorkerNotice) => void): Promise<UnlistenFn> =>
  listen<WorkerNotice>('worker-link', event => f(event.payload));
