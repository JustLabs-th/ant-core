import { Server, RefreshCw } from 'lucide-react';
import type { Worker } from '@/lib/workers';
import type { WorkerDisplayState } from '@/lib/worker-state';
const labels: Record<WorkerDisplayState, string> = {
  'signed-out': 'Signed out', checking: 'Checking availability', 'discovery-error': 'Discovery unavailable', unavailable: 'Worker unavailable', offline: 'Worker offline', connecting: 'Connecting', connected: 'Connected', 'connection-error': 'Connection interrupted', 'not-connected': 'Not connected',
};
export function WorkerConnection({ worker, state, sessionId, cwd, recovering, loading, onRefresh, onReconnect }: { worker: Worker; state: WorkerDisplayState; sessionId: string | null; cwd?: string; recovering: boolean; loading: boolean; onRefresh: () => void; onReconnect: () => void }) {
  const canReconnect = state === 'connection-error' || state === 'not-connected';
  return <section aria-label="Remote execution" className="mb-2 flex flex-col gap-1 rounded-md border bg-muted/20 px-3 py-2 text-xs">
    <div className="flex flex-wrap items-center gap-2">
      <Server className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
      <span className="min-w-0 flex-1 truncate font-medium" title={worker.label}>Remote · {worker.label}</span>
      <span role="status" className={state === 'connected' && !recovering ? 'text-green-600 dark:text-green-400' : 'text-muted-foreground'}>{recovering ? 'Recovering session…' : labels[state]}</span>
      <button type="button" onClick={onRefresh} disabled={loading} aria-label="Refresh worker availability" className="rounded p-1 hover:bg-muted disabled:opacity-50"><RefreshCw className={`size-3.5 ${loading ? 'animate-spin motion-reduce:animate-none' : ''}`} aria-hidden="true" /></button>
      {canReconnect && <button type="button" disabled={recovering} onClick={onReconnect} className="rounded border px-2 py-1 hover:bg-muted disabled:opacity-50">Reconnect</button>}
    </div>
    {cwd && <p className="truncate text-muted-foreground" title={cwd}>Workspace: {cwd}</p>}
    {sessionId && <p className="truncate text-muted-foreground" title={sessionId}>Session: {sessionId}</p>}
    {(state === 'offline' || state === 'discovery-error') && <p className="text-muted-foreground">Availability is not confirmed. Refresh before sending or approving new work.</p>}
    {state === 'connection-error' && <p className="text-muted-foreground">Reconnect to reload this session. Interrupted work is not automatically resent.</p>}
  </section>;
}
