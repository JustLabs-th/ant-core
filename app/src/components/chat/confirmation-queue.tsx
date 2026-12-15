import { useRef, useState } from 'react';
import { Confirmation, type ConfirmationRequest } from '@/components/chat/confirmation';
import { approvalKey, canRememberApproval, approvalTitle } from '@/lib/approval-state';
import type { Decision } from '@/lib/codex';

export interface QueuedConfirmation {
  messageId: string;
  request: ConfirmationRequest;
}

/** Requests remain in FIFO order. Never advance optimistically or offer a bulk approval. */
export function ConfirmationQueue({ items, onResolve, disabled = false }: {
  items: QueuedConfirmation[];
  onResolve: (messageId: string, confirmationId: string, decision: Decision, answer?: string) => void | Promise<void>;
  disabled?: boolean;
}) {
  const lock = useRef<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<{ key: string; text: string } | null>(null);
  const first = items[0];
  if (!first) return null;
  const key = approvalKey(first.messageId, first.request.id);
  async function resolve(decision: Decision, answer?: string) {
    if (disabled || lock.current !== null || first.request.state !== 'requested') return;
    if (decision === 'always' && !canRememberApproval(first.request)) return;
    lock.current = key;
    setBusy(key);
    setError(null);
    try {
      await onResolve(first.messageId, first.request.id, decision, answer);
    } catch (err) {
      setError({ key, text: err instanceof Error ? err.message : 'Could not submit decision. Check connection and try again.' });
    } finally {
      lock.current = null;
      setBusy(null);
    }
  }
  return (
    <div className="mb-3 flex flex-col gap-2" role="region" aria-label="Waiting for approval">
      <div className="flex items-center justify-between gap-2 px-1 text-xs">
        <span className="font-medium">{items.length} {items.length === 1 ? 'request' : 'requests'} waiting</span>
        {busy && <span role="status" className="text-muted-foreground">Submitting decision…</span>}
        {!busy && disabled && <span role="status" className="text-muted-foreground">Reconnect to respond</span>}
      </div>
      <Confirmation key={key} className="bg-background shadow-sm" position={items.length > 1 ? `1 of ${items.length}` : undefined}
        request={first.request} disabled={disabled || busy !== null}
        onApprove={() => void resolve('approve')} onAlways={canRememberApproval(first.request) ? () => void resolve('always') : undefined}
        onDeny={() => void resolve('deny')} onAnswer={answer => void resolve(answer ? 'approve' : 'deny', answer)} />
      {error?.key === key && <p role="alert" className="break-words px-1 text-xs text-destructive">{error.text}</p>}
      {items.length > 1 && <details className="rounded-md border px-2 py-1 text-xs text-muted-foreground">
        <summary className="cursor-pointer">{items.length - 1} queued after this request</summary>
        <ol className="mt-1 max-h-24 space-y-1 overflow-y-auto">
          {items.slice(1).map(item => <li key={approvalKey(item.messageId, item.request.id)} className="truncate" title={item.request.command}>{approvalTitle(item.request.kind)} · {item.request.command}</li>)}
        </ol>
      </details>}
    </div>
  );
}
