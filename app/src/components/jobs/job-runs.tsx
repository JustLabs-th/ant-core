import { useEffect, useState } from 'react';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { RefreshCw, Copy } from 'lucide-react';
import { stillRunning, type JobRun } from '@/lib/job-draft';
import { jobRuns } from '@/lib/jobs';
import { durationLabel, runTone, sortRuns, type RunFilter, matchesRun } from '@/lib/job-dashboard';
import { copyText } from '@/lib/clipboard';

export function JobRuns({ jobId, version, canRunAgain, onRunAgain }: { jobId: string; version: number; canRunAgain?: boolean; onRunAgain?: () => void }) {
  const [snapshot, setSnapshot] = useState<{ id: string; runs: JobRun[] } | null>(null);
  const [error, setError] = useState('');
  const [revision, setRevision] = useState(0);
  const [filter, setFilter] = useState<RunFilter>('all');
  const [copied, setCopied] = useState('');
  const [loading, setLoading] = useState(false);
  const runs = snapshot?.id === jobId ? snapshot.runs : null;
  useEffect(() => {
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const look = async () => {
      setLoading(true);
      try {
        const list = await jobRuns(jobId);
        if (!live) return;
        setSnapshot({ id: jobId, runs: list });
        setError('');
        timer = setTimeout(() => void look(), stillRunning(list) ? 3000 : 15000);
      } catch (reason) {
        if (live) { setError(String(reason)); timer = setTimeout(() => void look(), 15000); }
      } finally {
        if (live) setLoading(false);
      }
    };
    void look();
    return () => { live = false; clearTimeout(timer); };
  }, [jobId, version, revision]);
  const visible = sortRuns(runs ?? []).filter(run => matchesRun(run.status, filter));
  return <div className="space-y-2">
    <div className="flex flex-wrap items-center gap-2">
      <select aria-label="Run status filter" className="rounded border bg-background px-2 py-1 text-xs" value={filter} onChange={event => setFilter(event.target.value as RunFilter)}>{(['all','running','completed','attention'] as const).map(value => <option key={value} value={value}>{value}</option>)}</select>
      <Button size="sm" variant="outline" disabled={loading} onClick={() => setRevision(n => n + 1)}><RefreshCw aria-hidden="true" />Refresh</Button>
      {loading && <span className="text-xs text-muted-foreground">Checking…</span>}
    </div>
    {error && <p role="alert" className="break-words text-xs text-destructive">{error}{runs ? ' · Last known results below.' : ''}</p>}
    {!runs && !error && <p className="text-sm text-muted-foreground">Loading runs…</p>}
    {runs && !visible.length && <p className="text-sm text-muted-foreground">{runs.length ? 'No matching runs.' : 'No runs yet.'}</p>}
    <ol className="space-y-2">{visible.map(run => <li key={run.id} className="rounded-lg border p-3 text-xs">
      <div className="flex flex-wrap items-center gap-2"><Badge variant={runTone(run.status)}>{run.status.replaceAll('_',' ')}</Badge><span className="text-muted-foreground">{new Date(run.started_at).toLocaleString()} · {run.trigger}</span></div>
      <p className="mt-1 text-muted-foreground">Duration: {durationLabel(run.started_at, run.ended_at)} · ID: {run.id}</p>
      {run.error && <p className="mt-2 whitespace-pre-wrap break-words text-destructive">{run.error}</p>}
      {run.answer && <details className="mt-2" open={run.status === 'running' || undefined}><summary className="cursor-pointer">Agent result</summary><pre className="mt-1 max-h-56 overflow-auto whitespace-pre-wrap break-words font-sans">{run.answer}</pre><Button size="sm" variant="ghost" onClick={async () => setCopied(await copyText(run.answer) ? run.id : '')}><Copy aria-hidden="true" />{copied === run.id ? 'Copied' : 'Copy result'}</Button></details>}
      {matchesRun(run.status,'attention') && canRunAgain && onRunAgain && <Button size="sm" variant="outline" className="mt-2" onClick={onRunAgain}>Run again</Button>}
    </li>)}</ol>
    <p className="text-[10px] text-muted-foreground">Pause prevents future triggers; it does not cancel an active run. Run again uses the current job configuration.</p>
  </div>;
}
