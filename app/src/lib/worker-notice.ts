import type { RpcMessage } from '@/lib/codex';
import type { EngineListener } from '@/lib/codex-transport';
import type { WorkerNotice } from '@/lib/worker-turns';

/**
 * Hands what a worker said in `session` to the chat, as the Codex on this computer would say it: a notification as an
 * event, a question (an approval card) as an approval, the session's end as a disconnection, and a refused frame as
 * an error. A notice about another session is not this chat's. Plain values, tested with Node alone.
 */
export function routeNotice(notice: WorkerNotice, session: string | undefined, listener: EngineListener) {
  if (!session || notice.session !== session) return;
  switch (notice.kind) {
    case 'event':
      listener.event(notice.body as RpcMessage);
      return;
    case 'question':
      listener.approval(notice.body as RpcMessage);
      return;
    case 'ended':
      listener.disconnected(notice.reason);
      return;
    case 'refused':
      listener.refused(notice.message);
      return;
  }
}
