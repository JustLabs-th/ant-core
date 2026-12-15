import { useMemo, useState } from 'react';
import { SquareTerminal, XIcon, CopyIcon, CheckIcon } from 'lucide-react';
import type { SandboxRunData } from '@/components/chat/sandbox-run';
import { EmptyState } from '@/components/panels/empty-state';
import { Button } from '@/components/ui/button';
import { ScrollArea } from '@/components/ui/scroll-area';
import { copyText } from '@/lib/clipboard';
import { OutputPreview } from '@/components/chat/output-preview';
import { filterRuns, runCounts, runStatusLabel, type RunFilter } from '@/lib/activity-state';

interface TerminalPanelProps {
  onClose: () => void;
  runs?: SandboxRunData[];
}

function RunOutput({ run }: { run: SandboxRunData }) {
  const [copied, setCopied] = useState(false);
  return (
    <div className="mb-3 rounded-md border p-2">
      <div className="mb-1 flex items-start gap-2">
        <p className="min-w-0 flex-1 whitespace-pre-wrap break-words text-muted-foreground">{run.code || run.title}</p>
        <span className={`shrink-0 text-[10px] ${run.state === 'error' ? 'text-destructive' : 'text-muted-foreground'}`}>{runStatusLabel(run.state)}</span>
        {run.output && <button type="button" aria-label={copied ? 'Copied output' : 'Copy output'} onClick={async () => setCopied(await copyText(run.output || ''))} className="rounded p-0.5 hover:bg-muted">
          {copied ? <CheckIcon className="size-3.5" aria-hidden="true" /> : <CopyIcon className="size-3.5" aria-hidden="true" />}
        </button>}
      </div>
      <OutputPreview output={run.output || (run.state === 'running' ? 'Waiting for output…' : 'No output reported')} />
    </div>
  );
}

const filters: RunFilter[] = ['all', 'running', 'completed', 'error', 'stopped'];
export function TerminalPanel({ onClose, runs = [] }: TerminalPanelProps) {
  const [filter, setFilter] = useState<RunFilter>('all');
  const counts = runCounts(runs);
  const visible = useMemo(() => filterRuns(runs, filter), [runs, filter]);
  const [limit, setLimit] = useState(40);
  const shown = visible.slice(-limit);
  return (
    <section aria-label="Terminal" className="flex h-56 shrink-0 flex-col border-t bg-background">
      <div className="flex items-center justify-between border-b px-3 py-1">
        <span className="flex items-center gap-2 text-sm font-medium"><SquareTerminal className="size-4" aria-hidden="true" />Terminal <span className="text-xs font-normal text-muted-foreground">{runs.length} tasks</span></span>
        <Button variant="ghost" size="icon-xs" aria-label="Close terminal" onClick={onClose}><XIcon aria-hidden="true" /></Button>
      </div>
      <div role="group" aria-label="Filter execution status" className="flex shrink-0 gap-1 overflow-x-auto border-b px-3 py-1">
        {filters.map(value => <button key={value} type="button" aria-pressed={filter === value} onClick={() => { setFilter(value); setLimit(40); }}
          className={`shrink-0 rounded px-2 py-1 text-xs ${filter === value ? 'bg-muted font-medium text-foreground' : 'text-muted-foreground hover:bg-muted/50'}`}>
          {value === 'all' ? 'All' : runStatusLabel(value)} {value === 'all' ? runs.length : counts[value]}
        </button>)}
      </div>
      {visible.length ? (
        <ScrollArea className="flex-1" viewportProps={{ className: 'px-4 py-2 font-mono text-xs' }}>
          {visible.length > shown.length && <button type="button" onClick={() => setLimit(n => n + 40)} className="mb-2 rounded border px-2 py-1 text-xs">Load earlier tasks ({visible.length - shown.length} hidden)</button>}
          {shown.map(run => <RunOutput key={run.id} run={run} />)}
        </ScrollArea>
      ) : (
        <EmptyState icon={SquareTerminal} title={runs.length ? 'No matching tasks' : 'No commands in this session yet'}
          detail={runs.length ? 'Choose another status filter' : 'Commands that ant runs and their output appear here'} />
      )}
    </section>
  );
}
