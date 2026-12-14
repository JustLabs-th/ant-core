import { useEffect, useState } from 'react';
import { Badge } from '@/components/ui/badge';
import { stillRunning, type JobRun } from '@/lib/job-draft';
import { jobRuns } from '@/lib/jobs';

/** A job's latest runs with what the agent answered; looked at again every 3 seconds while one is running. */
export function JobRuns({ jobId, version }: { jobId: string; version: number }) {
  const [runs, setRuns] = useState<JobRun[] | null>(null);
  const [error, setError] = useState('');

  // Read when the job changes or a run starts (`version`), then again while one is going.
  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const look = async () => {
      try {
        const list = await jobRuns(jobId);
        if (!live) return;
        setRuns(list);
        setError('');
        if (stillRunning(list)) timer = setTimeout(() => void look(), 3000);
      } catch (reason) {
        if (live) setError(String(reason));
      }
    };
    setRuns(null);
    void look();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [jobId, version]);

  if (error) {
    return (
      <p role="alert" className="text-sm text-destructive">
        {error}
      </p>
    );
  }
  if (!runs) return <p className="text-sm text-muted-foreground">Loading the runs…</p>;
  if (runs.length === 0) return <p className="text-sm text-muted-foreground">No runs yet. Press Run now to try it.</p>;
  return (
    <ol className="space-y-2">
      {runs.map(run => (
        <li key={run.id} className="rounded-lg border p-3 text-xs">
          <div className="flex flex-wrap items-center gap-2">
            <Badge
              variant={run.status === 'completed' ? 'secondary' : run.status === 'running' ? 'outline' : 'destructive'}
            >
              {run.status}
            </Badge>
            <span className="text-muted-foreground">
              {new Date(run.started_at).toLocaleString()} · {run.trigger}
            </span>
          </div>
          {run.error && <p className="mt-2 text-destructive">{run.error}</p>}
          {run.answer && <p className="mt-2 max-h-56 overflow-auto whitespace-pre-wrap">{run.answer}</p>}
        </li>
      ))}
    </ol>
  );
}
