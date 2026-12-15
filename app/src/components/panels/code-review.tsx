import { useMemo, useState } from 'react';
import { ChevronLeft, ChevronRight, Copy, Check, FileDiff } from 'lucide-react';
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { copyText } from '@/lib/clipboard';
import { changeLabel, parsePatch, type ReviewFile } from '@/lib/code-review';

const PAGE_SIZE = 500;
const tone = { add: 'bg-green-500/10 text-green-700 dark:text-green-300', remove: 'bg-red-500/10 text-red-700 dark:text-red-300', context: '', header: 'bg-muted text-muted-foreground', raw: '' };
function PatchViewer({ files }: { files: ReviewFile[] }) {
  const [query, setQuery] = useState('');
  const [selected, setSelected] = useState(files[0]?.path ?? '');
  const [patchIndex, setPatchIndex] = useState(0);
  const [page, setPage] = useState(0);
  const [copied, setCopied] = useState(false);
  const visible = files.filter(file => file.path.toLowerCase().includes(query.trim().toLowerCase()));
  const file = visible.find(file => file.path === selected) ?? visible[0];
  const index = Math.min(patchIndex, Math.max(0, (file?.patches.length ?? 1) - 1));
  const patch = file?.patches[index];
  const diff = patch?.change.diff ?? '';
  const parsed = useMemo(() => parsePatch(diff, patch?.change.kind?.type), [diff, patch?.change.kind?.type]);
  const pages = Math.max(1, Math.ceil(parsed.rows.length / PAGE_SIZE));
  const currentPage = Math.min(page, pages - 1);
  function resetPatch() { setPatchIndex(0); setPage(0); setCopied(false); }
  function selectPatch(next: number) { setPatchIndex(next); setPage(0); setCopied(false); }
  return (
    <div className="flex min-h-0 flex-1 flex-col overflow-hidden md:flex-row">
      <aside className="flex max-h-44 shrink-0 flex-col border-b md:max-h-none md:w-64 md:border-r md:border-b-0">
        <div className="p-2">
          <input value={query} onChange={e => { setQuery(e.target.value); resetPatch(); }} aria-label="Filter review files" placeholder="Filter files..." className="w-full rounded-md border bg-transparent px-2 py-1.5 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring" />
        </div>
        <div className="min-h-0 flex-1 overflow-auto px-2 pb-2">
          {visible.map(item => <button key={item.path} type="button" onClick={() => { setSelected(item.path); resetPatch(); }} aria-current={file?.path === item.path ? 'true' : undefined}
            className={`flex w-full min-w-0 items-center gap-2 rounded px-2 py-1.5 text-left text-xs ${file?.path === item.path ? 'bg-muted text-foreground' : 'text-muted-foreground hover:bg-muted/50'}`}>
            <FileDiff className="size-3.5 shrink-0" aria-hidden="true" /><span className="min-w-0 flex-1 truncate" title={item.path}>{item.path}</span><span>{item.patches.length}</span>
          </button>)}
          {!visible.length && <p className="p-2 text-xs text-muted-foreground">No matching files</p>}
        </div>
      </aside>
      <div className="flex min-h-0 min-w-0 flex-1 flex-col">
        {patch && file ? <>
          <div className="flex shrink-0 flex-wrap items-center gap-2 border-b px-3 py-2 text-xs">
            <span className="min-w-0 flex-1 break-all font-medium">{file.path}</span>
            <span className="text-muted-foreground">{changeLabel(patch.change)}</span>
            {parsed.mode !== 'raw' && <span className="tabular-nums"><span className="text-green-600 dark:text-green-400">+{parsed.added}</span> <span className="text-destructive">−{parsed.removed}</span></span>}
            <Button variant="ghost" size="sm" disabled={!diff} onClick={async () => setCopied(await copyText(diff))}>{copied ? <Check /> : <Copy />}{copied ? 'Copied' : 'Copy patch'}</Button>
          </div>
          {(patch.change.kind?.move_path || patch.change.kind?.movePath) && <p className="shrink-0 break-all border-b px-3 py-1 text-xs text-muted-foreground">Moved to {patch.change.kind.move_path || patch.change.kind.movePath}</p>}
          <div className="flex shrink-0 flex-wrap items-center gap-2 border-b px-3 py-1 text-xs text-muted-foreground">
            <Button size="icon-xs" variant="ghost" aria-label="Previous patch" disabled={index === 0} onClick={() => selectPatch(index - 1)}><ChevronLeft /></Button>
            Patch {index + 1} of {file.patches.length}
            <Button size="icon-xs" variant="ghost" aria-label="Next patch" disabled={index + 1 === file.patches.length} onClick={() => selectPatch(index + 1)}><ChevronRight /></Button>
            {parsed.mode === 'raw' && <span>Unstructured patch · counts unavailable</span>}
          </div>
          <div className="min-h-0 flex-1 overflow-auto font-mono text-xs" tabIndex={0} aria-label="Recorded patch">
            {parsed.rows.length ? <table className="w-full border-collapse text-left"><thead className="sticky top-0 bg-muted text-muted-foreground"><tr><th className="w-12 px-2 py-1 font-normal">Old</th><th className="w-12 px-2 font-normal">New</th><th className="px-2 font-normal">Change</th></tr></thead><tbody>
              {parsed.rows.slice(currentPage * PAGE_SIZE, (currentPage + 1) * PAGE_SIZE).map((row, i) => <tr key={currentPage * PAGE_SIZE + i} className={tone[row.type]}>
                <td className="select-none px-2 text-right tabular-nums text-muted-foreground">{row.old ?? ''}</td><td className="select-none px-2 text-right tabular-nums text-muted-foreground">{row.next ?? ''}</td>
                <td className="whitespace-pre px-2"><span aria-hidden="true">{row.type === 'add' ? '+' : row.type === 'remove' ? '-' : row.type === 'context' ? ' ' : ''}</span>{row.text || ' '}</td>
              </tr>)}
            </tbody></table> : <p className="p-4 text-muted-foreground">No patch content was reported.</p>}
          </div>
          {pages > 1 && <div className="flex shrink-0 items-center justify-end gap-2 border-t px-3 py-1 text-xs"><Button size="icon-xs" variant="ghost" aria-label="Previous diff page" disabled={currentPage === 0} onClick={() => setPage(currentPage - 1)}><ChevronLeft /></Button>Page {currentPage + 1} of {pages}<Button size="icon-xs" variant="ghost" aria-label="Next diff page" disabled={currentPage + 1 === pages} onClick={() => setPage(currentPage + 1)}><ChevronRight /></Button></div>}
        </> : <p className="p-4 text-xs text-muted-foreground">Select a recorded file.</p>}
      </div>
    </div>
  );
}

export function ReviewButton({ files, compact = false }: { files: ReviewFile[]; compact?: boolean }) {
  const [open, setOpen] = useState(false);
  if (!files.length) return null;
  return <>
    <Button size={compact ? 'xs' : 'sm'} variant="outline" onClick={() => setOpen(true)}><FileDiff aria-hidden="true" />Review patches ({files.length})</Button>
    <Dialog open={open} onOpenChange={setOpen}>
      <DialogContent className="h-[85svh] max-h-[85svh] max-w-5xl gap-2 overflow-hidden">
        <DialogHeader className="pr-14"><DialogTitle>Code review</DialogTitle><DialogDescription>Completed Codex patches, in recorded order per file. Not a live Git diff.</DialogDescription></DialogHeader>
        {open && <PatchViewer files={files} />}
      </DialogContent>
    </Dialog>
  </>;
}
