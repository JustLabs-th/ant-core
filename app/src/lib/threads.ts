import type { CodexThread } from '@/lib/codex';

/**
 * Puts threads Codex reported (a `thread/started` notification, a `thread/list` page, a `thread/read`) into the
 * known threads. Only the app's verified `thread/start` and `thread/resume` responses say whether the company's
 * policy notice applies, so a thread from anywhere else keeps the notice it already had.
 */
export function mergeThreads(known: Record<string, CodexThread>, reported: CodexThread[]): Record<string, CodexThread> {
  const merged = { ...known };
  for (const thread of reported) {
    const notice = known[thread.id]?.companyPolicyNotice;
    merged[thread.id] = notice && !thread.companyPolicyNotice ? { ...thread, companyPolicyNotice: notice } : thread;
  }
  return merged;
}
