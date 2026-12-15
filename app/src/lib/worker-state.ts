import type { Worker } from './workers';

export type WorkerDisplayState = 'signed-out' | 'checking' | 'discovery-error' | 'unavailable' | 'offline' | 'connecting' | 'connected' | 'connection-error' | 'not-connected';
export function workerAvailable(worker: Pick<Worker, 'online'> | undefined, signedIn: boolean, discoveryError: string): boolean {
  return signedIn && !discoveryError && worker?.online === true;
}
export function workerDisplayState(worker: Pick<Worker, 'online'> | undefined, signedIn: boolean, discoveryError: string, checked: boolean, connection: string): WorkerDisplayState {
  if (!signedIn) return 'signed-out';
  if (discoveryError) return 'discovery-error';
  if (!checked) return 'checking';
  if (!worker) return 'unavailable';
  if (!worker.online) return 'offline';
  if (connection === 'ready') return 'connected';
  if (connection === 'connecting') return 'connecting';
  if (connection === 'error') return 'connection-error';
  return 'not-connected';
}
