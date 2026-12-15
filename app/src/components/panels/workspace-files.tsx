import { useState } from 'react';
import { FileIcon, CopyIcon, CheckIcon } from 'lucide-react';
import { copyText } from '@/lib/clipboard';
import type { ChangedFileRow } from '@/lib/workspace';

export function WorkspaceFiles({ files }: { files: ChangedFileRow[] }) {
  const [query, setQuery] = useState('');
  const [copied, setCopied] = useState<string | null>(null);
  const visible = files.filter(file => file.path.toLowerCase().includes(query.trim().toLowerCase()));
  return <div className="mt-1 flex min-w-0 flex-col gap-2">
    <h4 className="text-xs font-medium">Changed files · {files.length}</h4>
    {files.length === 0 ? <p className="text-xs text-muted-foreground">No changed files reported for this session</p> : <>
      <input value={query} onChange={event => setQuery(event.target.value)} aria-label="Filter changed files" placeholder="Filter paths..." className="min-w-0 rounded-md border bg-transparent px-2 py-1.5 text-xs outline-none focus-visible:ring-2 focus-visible:ring-ring" />
      <ul className="max-h-64 overflow-y-auto">
        {visible.map(file => <li key={file.path} className="flex min-w-0 items-center gap-1.5 py-1 text-xs">
          <FileIcon className="size-3.5 shrink-0 text-muted-foreground" aria-hidden="true" />
          <span className="min-w-0 flex-1 truncate" title={file.path}>{file.path}</span>
          {file.created && <span className="shrink-0 text-[10px] text-green-600 dark:text-green-400">New</span>}
          <button type="button" aria-label={`Copy path ${file.path}`} onClick={async () => setCopied(await copyText(file.path) ? file.path : null)} className="shrink-0 rounded p-1 hover:bg-muted">
            {copied === file.path ? <CheckIcon className="size-3" aria-hidden="true" /> : <CopyIcon className="size-3" aria-hidden="true" />}
          </button>
        </li>)}
      </ul>
      {!visible.length && <p className="text-xs text-muted-foreground">No matching paths</p>}
    </>}
    <p className="text-[10px] text-muted-foreground">Session changes only, not the entire filesystem.</p>
  </div>;
}
