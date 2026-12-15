import type { ConfirmationRequest } from '../components/chat/confirmation';

export function approvalKind(method: string): NonNullable<ConfirmationRequest['kind']> {
  if (method === 'item/permissions/requestApproval') return 'permissions';
  if (method === 'item/fileChange/requestApproval') return 'files';
  if (method === 'item/tool/requestUserInput') return 'question';
  return 'command';
}
export function approvalKey(messageId: string, requestId: string): string {
  return JSON.stringify([messageId, requestId]);
}
export function canRememberApproval(request: Pick<ConfirmationRequest, 'kind' | 'remember'>): boolean {
  return (request.kind === 'command' || request.kind === 'files' || request.kind === undefined) && !!request.remember?.trim();
}
export function approvalTitle(kind?: ConfirmationRequest['kind']): string {
  if (kind === 'permissions') return 'Allow additional access?';
  if (kind === 'files') return 'Allow file changes?';
  if (kind === 'question') return 'Agent question';
  return 'Allow command?';
}
export function approvalOutcome(request: Pick<ConfirmationRequest, 'kind' | 'state' | 'decision' | 'answer'>): string {
  if (request.state === 'requested') return 'Waiting';
  if (request.state === 'resolved') return 'Resolved by engine';
  if (request.state === 'expired') return 'Connection ended · decision not confirmed';
  if (request.kind === 'question') return request.state === 'approved' ? 'Answered' : 'Skipped';
  if (request.state === 'denied') return 'Denied';
  if (request.decision === 'always') return 'Approved for session';
  if (request.decision === 'approve') return request.kind === 'permissions' ? 'Approved for turn' : 'Approved once';
  return 'Approved';
}

/** A connection boundary invalidates outstanding cards, not already recorded decisions. */
export function expirePendingApprovals(requests?: ConfirmationRequest[]): ConfirmationRequest[] | undefined {
  if (!requests?.some(request => request.state === 'requested')) return requests;
  return requests.map(request => request.state === 'requested' ? { ...request, state: 'expired' } : request);
}
