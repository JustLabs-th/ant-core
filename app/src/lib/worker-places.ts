import { useEffect, useReducer, useState, useSyncExternalStore } from 'react';
import { CodexClient } from '@/lib/codex';
import { workerTransport } from '@/lib/codex-transport';
import { listWorkers, type Worker } from '@/lib/workers';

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

/** The workers this person may drive, looked at again every half minute while they are signed in. */
export function useWorkers(signedIn: boolean) {
  const [workers, setWorkers] = useState<Worker[]>([]);
  useEffect(() => {
    if (!signedIn) return setWorkers([]);
    let live = true;
    const look = () =>
      listWorkers().then(
        list => live && setWorkers(list),
        () => {},
      );
    void look();
    const again = setInterval(look, 30_000);
    return () => {
      live = false;
      clearInterval(again);
    };
  }, [signedIn]);
  return workers;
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
