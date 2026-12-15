import { useState } from 'react';
import { CircleGauge } from 'lucide-react';
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription } from '@/components/ui/dialog';
import { InputGroupButton } from '@/components/ui/input-group';
import { contextMetrics } from '@/lib/model-choice';
import { formatTokens } from '@/components/chat/turn-activity';
import type { ThreadUsage } from '@/lib/codex';

export function ContextIndicator({ usage }: { usage?: ThreadUsage }) {
  const [open, setOpen] = useState(false);
  const metrics = contextMetrics(usage);
  const label = !usage ? 'Context: —' : metrics.percent === null ? `Context: ${formatTokens(metrics.used)}` : `Context: ${metrics.percent}%`;
  return <>
    <InputGroupButton type="button" size="xs" variant="ghost" aria-label={label} title="View reported context and token usage" onClick={() => setOpen(true)}><CircleGauge aria-hidden="true" />{label}{usage?.stale ? '*' : ''}</InputGroupButton>
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="max-w-sm">
        <DialogHeader><DialogTitle>Context &amp; tokens</DialogTitle><DialogDescription>Reported by the engine for this session. Not an estimate of the next request.</DialogDescription></DialogHeader>
        <div className="space-y-3 px-4 pb-4 text-sm">
          {!usage ? <p className="text-muted-foreground">No usage reported yet.</p> : <>
            <p>{formatTokens(metrics.used)}{metrics.window !== null ? ` / ${formatTokens(metrics.window)}` : ''} tokens · latest model call</p>
            {metrics.percent !== null && <div role="progressbar" aria-label="Context usage" aria-valuemin={0} aria-valuemax={100} aria-valuenow={metrics.percent} className="h-2 overflow-hidden rounded-full bg-muted"><div className="h-full bg-primary" style={{width: `${metrics.percent}%`}} /></div>}
            <dl className="grid grid-cols-[1fr_auto] gap-2 text-xs">
              {([['New input',metrics.fresh],['Cached input',metrics.cached],['Output (reported)',metrics.output],['Thinking (reported separately)',metrics.reasoning],['Remaining context',metrics.free],['Session total',usage.total.total]] as const).map(([name,value]) => <div key={name} className="contents"><dt className="text-muted-foreground">{name}</dt><dd className="tabular-nums">{value === null ? 'Unknown' : formatTokens(value)}</dd></div>)}
            </dl>
            {usage.stale && <p className="text-xs text-muted-foreground">Context was compacted; these numbers are from the previous call.</p>}
          </>}
        </div>
      </DialogContent>
    </Dialog>
  </>;
}
