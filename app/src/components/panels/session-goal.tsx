import { useEffect, useState } from 'react';
import { EditTextDialog } from '@/components/dialogs/edit-text-dialog';
import { codex, useCodex } from '@/lib/codex';

export function SessionGoal({ threadId, running }: { threadId: string; running: boolean }) {
  const engine = useCodex();
  if (engine.status !== 'ready' || engine.info?.company !== false) return null;
  return <GoalEditor key={engine.info.connectionId} threadId={threadId} running={running} />;
}

function GoalEditor({ threadId, running }: { threadId: string; running: boolean }) {
  const [goal, setGoal] = useState<Awaited<ReturnType<typeof codex.goal>>['goal']>();
  const [error, setError] = useState('');
  const [editing, setEditing] = useState(false);
  const [revision, setRevision] = useState(0);

  useEffect(() => {
    let current = true;
    codex.goal(threadId).then(
      ({ goal }) => { if (current) { setGoal(goal); setError(''); } },
      error => { if (current) setError(String(error)); },
    );
    return () => { current = false; };
  }, [threadId, running, revision]);

  return (
    <section className="flex flex-col gap-1.5 border-b px-4 py-3">
      <h3 className="text-xs font-medium text-muted-foreground">Goal</h3>
      {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
      {goal && <p className="whitespace-pre-wrap break-words text-sm">{goal.objective}</p>}
      {goal && <p className="text-xs text-muted-foreground">{goal.status}</p>}
      <button type="button" disabled={running || goal === undefined || !!error} onClick={() => setEditing(true)}
        className="w-fit rounded-md border px-2 py-1 text-xs hover:bg-muted disabled:opacity-50">
        {goal ? 'Edit goal' : 'Set goal'}
      </button>
      {editing && (
        <EditTextDialog
          title={goal ? 'Edit goal' : 'Set goal'}
          description="The objective Codex should work toward in this session."
          initial={goal?.objective ?? ''}
          rows={4}
          onSave={async text => {
            await codex.setGoal(threadId, text.trim());
            setRevision(value => value + 1);
          }}
          onDelete={goal ? async () => {
            await codex.clearGoal(threadId);
            setRevision(value => value + 1);
          } : undefined}
          onClose={() => setEditing(false)}
        />
      )}
    </section>
  );
}
