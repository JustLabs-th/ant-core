import { Confirmation, type ConfirmationRequest } from '@/components/chat/confirmation';
import type { Decision } from '@/lib/codex';

export interface QueuedConfirmation {
  messageId: string;
  request: ConfirmationRequest;
}

/**
 * Requests waiting for an answer, stacked: one card at a time, the next one appears once this one is
 * answered. Sits above the prompt input so it cannot be scrolled out of sight.
 */
export function ConfirmationQueue({
  items,
  onResolve,
}: {
  items: QueuedConfirmation[];
  onResolve: (messageId: string, confirmationId: string, decision: Decision, answer?: string) => void;
}) {
  if (items.length === 0) return null;
  const [first] = items;
  return (
    <div className="relative mb-5" role="region" aria-label="Waiting for approval">
      {items.length > 2 && (
        <div aria-hidden="true" className="absolute inset-x-6 -bottom-4 top-4 rounded-xl border bg-muted shadow-sm" />
      )}
      {items.length > 1 && (
        <div
          aria-hidden="true"
          className="absolute inset-x-3 -bottom-2 top-2 rounded-xl border bg-muted/80 shadow-sm"
        />
      )}
      <Confirmation
        key={first.request.id}
        className="relative bg-background shadow-sm"
        position={items.length > 1 ? `${items.length} waiting` : undefined}
        request={first.request}
        onApprove={() => onResolve(first.messageId, first.request.id, 'approve')}
        onAlways={() => onResolve(first.messageId, first.request.id, 'always')}
        onDeny={() => onResolve(first.messageId, first.request.id, 'deny')}
        onAnswer={answer => onResolve(first.messageId, first.request.id, answer ? 'approve' : 'deny', answer)}
      />
    </div>
  );
}
