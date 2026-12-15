import { useCallback, useEffect, useReducer, useState, useSyncExternalStore } from 'react';
import { CodexClient } from '@/lib/codex';
import { workerTransport } from '@/lib/codex-transport';
import { listWorkers, type Worker } from '@/lib/workers';
import { notifyError } from '@/lib/notifications';

export { placeOf, workerOf } from '@/lib/place';

const clients = new Map<string, CodexClient>();

/** The chat's client for `worker`, one per worker while the app runs. */
export function workerClient(worker: string): CodexClient {
  let client = clients.get(worker);
  if (!client) {
    client = new CodexClient(workerTransport(worker));
    clients.set(worker, client);
  }
  return client;
}

/** Discovery is independent of a worker's live Codex connection. Preserve the last list on a transient error. */
export function useWorkers(signedIn: boolean) {
  const [state, setState] = useState<{ workers: Worker[]; loading: boolean; error: string; checked: boolean }>({ workers: [], loading: false, error: '', checked: false });
  const [revision, setRevision] = useState(0);
  const refresh = useCallback(() => setRevision(n => n + 1), []);
  useEffect(() => {
    if (!signedIn) {
      setState({ workers: [], loading: false, error: '', checked: false });
      return;
    }
    let live = true;
    let inFlight = false;
    const look = async () => {
      if (inFlight) return;
      inFlight = true;
      setState(previous => ({ ...previous, loading: true }));
      try {
        const list = await listWorkers();
        if (live) setState({ workers: list, loading: false, error: '', checked: true });
      } catch (error) {
        if (live) {
          notifyError('Worker discovery', error);
          setState(previous => ({ ...previous, loading: false, error: String(error) || 'Worker discovery failed', checked: true }));
        }
      } finally {
        inFlight = false;
      }
    };
    void look();
    const again = setInterval(look, 30_000);
    return () => {
      live = false;
      clearInterval(again);
    };
  }, [signedIn, revision]);
  return signedIn ? { ...state, refresh } : { workers: [] as Worker[], loading: false, error: '', checked: false, refresh };
}

const none = () => () => {};
const empty = () => null;

/** The snapshot of `worker`'s client, or null when no worker is given. */
export function useWorkerClient(worker: string | null) {
  const client = worker ? workerClient(worker) : null;
  return useSyncExternalStore(client ? client.subscribe : none, client ? client.getSnapshot : empty);
}

/** The snapshots of these workers' clients, kept current: the sidebar lists every worker's chats. */
export function useWorkerSnapshots(workers: string[]) {
  const key = workers.join('\n');
  const [, changed] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    const stops = key ? key.split('\n').map(id => workerClient(id).subscribe(changed)) : [];
    return () => stops.forEach(stop => stop());
  }, [key]);
  return Object.fromEntries(workers.map(id => [id, workerClient(id).getSnapshot()]));
}
