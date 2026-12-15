import { useState } from 'react';
import { OUTPUT_BATCH, outputTail } from '@/lib/render-performance';

export function OutputPreview({output}:{output:string}) {
  const [limit,setLimit]=useState(OUTPUT_BATCH);
  const view=outputTail(output,limit);
  return <div className="min-w-0">
    {view.hidden>0 && <div className="flex flex-wrap items-center gap-2 px-2 pt-1 text-[10px] text-muted-foreground">
      <span>{view.hidden.toLocaleString()} earlier characters hidden · copy returns all available output</span>
      <button type="button" onClick={()=>setLimit(n=>n+OUTPUT_BATCH)} className="rounded border px-2 py-1 hover:bg-muted">Load earlier output</button>
    </div>}
    {limit>OUTPUT_BATCH && <button type="button" onClick={()=>setLimit(OUTPUT_BATCH)} className="m-1 rounded border px-2 py-1 text-[10px] hover:bg-muted">Show recent output only</button>}
    <pre className="max-h-60 overflow-auto whitespace-pre-wrap break-words p-2 font-mono text-[11px] leading-relaxed">{view.text}</pre>
  </div>;
}
