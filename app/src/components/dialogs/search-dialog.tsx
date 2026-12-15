import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import { FolderOpen, MessageSquare, Search, Server } from 'lucide-react';
import type { Project } from '@/components/dialogs/new-project-dialog';
import type { Session } from '@/components/layout/app-sidebar';
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';
import { workspaceResults, type WorkspaceScope } from '@/lib/workspace';

interface SearchDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  projects: Project[];
  workers?: { place: Project; online: boolean }[];
  sessions: Record<string, Session[]>;
  onSelectProject: (project: Project) => void;
  onSelectSession: (session: Session, project: Project) => void;
}
const scopes: { value: WorkspaceScope; label: string }[] = [
  { value: 'all', label: 'All' }, { value: 'local', label: 'Local' }, { value: 'remote', label: 'Workers' },
];
export function SearchDialog({ open, onOpenChange, projects, workers = [], sessions, onSelectProject, onSelectSession }: SearchDialogProps) {
  const [query, setQuery] = useState('');
  const [scope, setScope] = useState<WorkspaceScope>('all');
  const [active, setActive] = useState(0);
  const listRef = useRef<HTMLDivElement>(null);
  const items = useMemo(() => workspaceResults(projects, workers, sessions, query, scope), [projects, workers, sessions, query, scope]);
  const selected = Math.min(active, Math.max(0, items.length - 1));
  useEffect(() => setActive(0), [query, open, scope]);
  useEffect(() => {
    listRef.current?.querySelector<HTMLElement>(`[data-index="${selected}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [selected]);
  function close() {
    setQuery('');
    setScope('all');
    onOpenChange(false);
  }
  function choose(item: (typeof items)[number]) {
    if (item.session) onSelectSession(item.session, item.project);
    else onSelectProject(item.project);
    close();
  }
  function handleKeyDown(event: KeyboardEvent<HTMLInputElement>) {
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const step = event.key === 'ArrowDown' ? 1 : -1;
      setActive(items.length ? (selected + step + items.length) % items.length : 0);
    } else if (event.key === 'Enter' && items[selected]) {
      event.preventDefault();
      choose(items[selected]);
    }
  }
  return (
    <Dialog open={open} onOpenChange={next => { if (!next) close(); else onOpenChange(true); }}>
      <DialogContent className="max-w-xl gap-0 overflow-hidden" showCloseButton={false}>
        <DialogTitle className="sr-only">Workspace search</DialogTitle>
        <DialogDescription className="sr-only">Search local projects, workers and their sessions</DialogDescription>
        <div className="flex items-center gap-2 border-b px-4 py-3">
          <Search className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
          <input autoFocus value={query} onChange={event => setQuery(event.target.value)} onKeyDown={handleKeyDown}
            placeholder="Search projects, workers or chats..." aria-label="Search workspaces and chats"
            role="combobox" aria-expanded="true" aria-controls="search-results"
            aria-activedescendant={items[selected] ? `search-${items[selected].key}` : undefined}
            className="min-w-0 flex-1 bg-transparent text-sm outline-none placeholder:text-muted-foreground" />
        </div>
        <div role="group" aria-label="Workspace scope" className="flex gap-1 border-b px-3 py-2">
          {scopes.map(item => <button key={item.value} type="button" aria-pressed={scope === item.value} onClick={() => setScope(item.value)}
            className={`rounded-md px-3 py-1 text-xs ${scope === item.value ? 'bg-muted font-medium text-foreground' : 'text-muted-foreground hover:bg-muted/50'}`}>{item.label}</button>)}
          <span className="ml-auto self-center text-xs text-muted-foreground">{items.length} results</span>
        </div>
        {!query.trim() && <p className="px-4 pt-2 text-xs text-muted-foreground">Recent chats and workspaces</p>}
        <div ref={listRef} id="search-results" role="listbox" className="max-h-80 overflow-y-auto p-2">
          {items.length === 0 ? <p className="px-3 py-6 text-center text-sm text-muted-foreground">No matching workspaces or chats</p> :
            items.map((item, index) => {
              const Icon = item.session ? MessageSquare : item.remote ? Server : FolderOpen;
              return <button key={item.key} id={`search-${item.key}`} type="button" role="option" aria-selected={index === selected}
                data-index={index} onMouseMove={() => setActive(index)} onClick={() => choose(item)}
                className={`flex w-full items-center gap-3 rounded-lg px-3 py-2 text-left text-sm ${index === selected ? 'bg-muted' : ''}`}>
                <Icon className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
                <span className="min-w-0 flex-1">
                  <span className="block truncate" title={item.title}>{item.title}</span>
                  <span className="block truncate text-xs text-muted-foreground" title={item.subtitle}>{item.subtitle}</span>
                </span>
                {item.remote && <span className="shrink-0 text-xs text-muted-foreground">{item.online ? 'Online' : 'Offline'}</span>}
              </button>;
            })}
        </div>
        <div className="flex items-center gap-4 border-t px-4 py-2 text-xs text-muted-foreground"><span>↑↓ Select</span><span>Enter Open</span><span>Esc Close</span></div>
      </DialogContent>
    </Dialog>
  );
}
