import { invoke, isTauri } from '@tauri-apps/api/core';
import { useEffect, useRef, useState } from 'react';

/** What a chat changed in its project folder, compared with before its first request. */
export interface Changes {
  added: number;
  removed: number;
  files: number;
  /** The changed and new files (relative to the project folder), for the Outputs list. */
  names: string[];
  /** Those of `names` that are new files. */
  created: string[];
}

const none: Changes = { added: 0, removed: 0, files: 0, names: [], created: [] };

/**
 * The chat's changes: read when it opens, every few seconds while it is working, and once more when it
 * stops (that is when the work has just been saved).
 */
export function useChanges(threadId: string | null, running: boolean): Changes {
  const [snapshot, setSnapshot] = useState<{ threadId: string; changes: Changes } | null>(null);
  const previous = useRef<{ threadId: string; running: boolean } | null>(null);

  useEffect(() => {
    if (!threadId || !isTauri()) {
      setSnapshot(null);
      previous.current = null;
      return;
    }
    let cancelled = false;
    const read = () =>
      invoke<Changes>('git_changes', { threadId })
        .then(next => !cancelled && setSnapshot({ threadId, changes: { ...none, ...next, names: next.names ?? [], created: next.created ?? [] } }))
        .catch(() => undefined);
    void read();
    const timer = running ? window.setInterval(read, 4000) : undefined;
    // The work is saved to the Git server just after a request finishes; look again shortly after.
    const settle = previous.current?.threadId === threadId && previous.current.running && !running ? window.setTimeout(read, 6000) : undefined;
    previous.current = { threadId, running };
    return () => {
      cancelled = true;
      if (timer) window.clearInterval(timer);
      if (settle) window.clearTimeout(settle);
    };
  }, [threadId, running]);

  return snapshot?.threadId === threadId ? snapshot.changes : none;
}
