import { useEffect, useState } from 'react';
import { useCompany } from '@/lib/company';
import {
  CalendarClock,
  ChevronDown,
  ChevronRight,
  Ellipsis,
  FolderPlus,
  Folder,
  MessageSquare,
  Loader2,
  Pencil,
  Plug,
  Plus,
  Search,
  Server,
  RefreshCw,
  Settings,
  Trash2,
  Workflow,
} from 'lucide-react';
import { Avatar, AvatarFallback } from '@/components/ui/avatar';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import {
  Sidebar,
  SidebarContent,
  SidebarFooter,
  SidebarGroup,
  SidebarMenu,
  SidebarMenuButton,
  SidebarMenuItem,
  SidebarRail,
  useSidebar,
} from '@/components/ui/sidebar';
import type { Project } from '@/components/dialogs/new-project-dialog';

export type Page = 'home' | 'connectors' | 'schedules' | 'jobs';

export interface Session {
  id: string;
  title: string;
  updatedAt?: number;
  /** `running`: the agent is working; `approval`: it waits for the user to approve something. */
  status?: 'running' | 'approval';
}

const VISIBLE_SESSIONS = 5;
const COLLAPSED_KEY = 'ant.sidebar.collapsed.v1';

function readCollapsed(): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(COLLAPSED_KEY) || '[]');
    return Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string') : [];
  } catch {
    return [];
  }
}

/** What a session is doing, as a small mark at the end of its row. */
function StatusMark({ status }: { status?: Session['status'] }) {
  if (status === 'running') {
    return <Loader2 className="size-3.5 shrink-0 animate-spin text-muted-foreground" aria-label="Working" />;
  }
  if (status === 'approval') {
    return (
      <span
        className="flex size-3.5 shrink-0 items-center justify-center"
        aria-label="Waiting for your approval"
        title="Waiting for your approval"
      >
        <span className="size-2 rounded-full bg-amber-500" />
      </span>
    );
  }
  return null;
}

interface ProjectGroupProps {
  project: Project;
  sessions: Session[];
  open: boolean;
  onToggle: () => void;
  activeSessionId: string | null;
  active: boolean;
  onSelectProject: (project: Project) => void;
  onSelectSession: (session: Session, project: Project) => void;
  onNewSession: (project: Project) => void;
  onDeleteProject: (project: Project) => void;
  onDeleteSession: (session: Session, project: Project) => void;
  onRenameProject: (project: Project) => void;
  onRenameSession: (session: Session, project: Project) => void;
  /** Set for a worker: its chats run there; it is not renamed or removed here, and says whether it is online. */
  worker?: { online: boolean; available?: boolean; connection?: string };
}

/** One project, or one worker: a small muted header that folds, then its sessions as plain rows. */
function ProjectGroup({
  project,
  sessions,
  open,
  onToggle,
  activeSessionId,
  active,
  onSelectProject,
  onSelectSession,
  onNewSession,
  onDeleteProject,
  onDeleteSession,
  onRenameProject,
  onRenameSession,
  worker,
}: ProjectGroupProps) {
  const [expanded, setExpanded] = useState(false);
  // Always show the open session, even when it is past the first few.
  const activeIndex = sessions.findIndex(s => s.id === activeSessionId);
  const limit = Math.max(VISIBLE_SESSIONS, activeIndex + 1);
  const visible = expanded ? sessions : sessions.slice(0, limit);
  const busy =
    sessions.find(s => s.status === 'approval')?.status ?? sessions.find(s => s.status === 'running')?.status;

  return (
    <div className="mt-3 first:mt-1">
      <div className="group/project flex h-7 items-center gap-1 pr-1 pl-2">
        <button
          type="button"
          aria-expanded={open}
          aria-label={`${open ? 'Collapse' : 'Expand'} ${project.name}`}
          onClick={onToggle}
          className="rounded p-1 text-muted-foreground hover:bg-sidebar-accent hover:text-foreground focus-visible:outline-2"
        >
          {open ? <ChevronDown className="size-3.5" aria-hidden="true" /> : <ChevronRight className="size-3.5" aria-hidden="true" />}
        </button>
        <button
          type="button"
          aria-current={active && !activeSessionId ? 'page' : undefined}
          onClick={() => onSelectProject(project)}
          title={worker ? `${project.name} · ${worker.online ? 'online' : 'offline'} · ${worker.connection === 'ready' ? 'connected' : worker.connection === 'connecting' ? 'connecting' : 'not connected'}` : project.path || project.name}
          className={`flex min-w-0 flex-1 items-center gap-1.5 rounded px-1 py-1 text-left text-xs font-medium hover:bg-sidebar-accent focus-visible:outline-2 ${active ? 'text-sidebar-foreground' : 'text-sidebar-foreground/70'}`}
        >
          {worker ? <Server className="size-3.5 shrink-0" aria-hidden="true" /> : <Folder className="size-3.5 shrink-0" aria-hidden="true" />}
          <span className="truncate">{project.name}</span>
          {worker && (
            <span
              className={`size-1.5 shrink-0 rounded-full ${worker.online ? 'bg-emerald-500' : 'bg-muted-foreground/40'}`}
              aria-label={worker.online ? 'online' : 'offline'}
            />
          )}
        </button>
        {/* A folded project still says when something in it needs attention. */}
        {!open && <StatusMark status={busy} />}
        <div className="ml-auto flex shrink-0 items-center opacity-100 md:opacity-0 md:group-hover/project:opacity-100 focus-within:opacity-100">
          <button
            type="button"
            aria-label={`${worker ? 'New chat on' : 'New session in'} ${project.name}`}
            title={worker && (!worker.online || worker.available === false) ? 'Worker unavailable' : worker ? 'New chat' : 'New session'}
            disabled={!!worker && (!worker.online || worker.available === false)}
            onClick={() => onNewSession(project)}
            className="rounded p-1 text-muted-foreground hover:bg-sidebar-accent hover:text-foreground"
          >
            <Plus className="size-3.5" aria-hidden="true" />
          </button>
          {!worker && (
            <DropdownMenu>
              <DropdownMenuTrigger
                render={
                  <button
                    type="button"
                    aria-label={`More options for ${project.name}`}
                    className="rounded p-1 text-muted-foreground hover:bg-sidebar-accent hover:text-foreground"
                  />
                }
              >
                <Ellipsis className="size-3.5" aria-hidden="true" />
              </DropdownMenuTrigger>
              <DropdownMenuContent align="start" className="w-44">
                <DropdownMenuItem onClick={() => window.setTimeout(() => onRenameProject(project), 0)}>
                  <Pencil aria-hidden="true" />
                  Rename project
                </DropdownMenuItem>
                <DropdownMenuSeparator />
                <DropdownMenuItem
                  className="text-destructive focus:text-destructive"
                  onClick={() => window.setTimeout(() => onDeleteProject(project), 0)}
                >
                  <Trash2 aria-hidden="true" />
                  Remove project
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
      </div>
      {open && (
        <SidebarMenu className="gap-px">
          {visible.map(session => (
            <SidebarMenuItem key={session.id} className="group/session" data-session-id={session.id}>
              <SidebarMenuButton
                isActive={active && session.id === activeSessionId}
                aria-current={active && session.id === activeSessionId ? 'page' : undefined}
                title={session.title}
                onClick={() => onSelectSession(session, project)}
                className="h-8 pr-12 font-normal data-active:font-normal data-active:shadow-[inset_2px_0_0_var(--sidebar-primary)]"
              >
                <span className="truncate">{session.title}</span>
              </SidebarMenuButton>
              <div className="absolute top-1/2 right-1.5 flex -translate-y-1/2 items-center">
                {/* The status mark gives way to the menu while the pointer is on the row. */}
                <span className="mr-1 md:mr-0 md:group-hover/session:hidden md:group-focus-within/session:hidden">
                  <StatusMark status={session.status} />
                </span>
                <DropdownMenu>
                  <DropdownMenuTrigger
                    render={
                      <button
                        type="button"
                        aria-label={`More options for ${session.title}`}
                        className="rounded p-1 text-muted-foreground opacity-100 md:opacity-0 md:group-hover/session:opacity-100 focus-visible:opacity-100 group-focus-within/session:opacity-100 hover:bg-sidebar-accent hover:text-foreground aria-expanded:opacity-100"
                      />
                    }
                  >
                    <Ellipsis className="size-3.5" aria-hidden="true" />
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="start" className="w-40">
                    <DropdownMenuItem disabled={!!worker && (!worker.online || worker.available === false)} onClick={() => window.setTimeout(() => onRenameSession(session, project), 0)}>
                      <Pencil aria-hidden="true" />
                      Rename
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      className="text-destructive focus:text-destructive"
                      disabled={!!worker && (!worker.online || worker.available === false)}
                      onClick={() => window.setTimeout(() => onDeleteSession(session, project), 0)}
                    >
                      <Trash2 aria-hidden="true" />
                      Archive
                    </DropdownMenuItem>
                  </DropdownMenuContent>
                </DropdownMenu>
              </div>
            </SidebarMenuItem>
          ))}
          {sessions.length === 0 && (
            <button
              type="button"
              disabled={!!worker && (!worker.online || worker.available === false)}
              onClick={() => onNewSession(project)}
              className="px-2 py-1.5 text-left text-sm text-muted-foreground hover:text-foreground"
            >
              {worker ? (!worker.online || worker.available === false ? 'Worker unavailable' : 'Start a chat on this worker') : 'Start a session'}
            </button>
          )}
          {sessions.length > limit && (
            <button
              type="button"
              onClick={() => setExpanded(v => !v)}
              className="px-2 py-1 text-left text-xs text-muted-foreground hover:text-foreground"
            >
              {expanded ? 'Show less' : `Show ${sessions.length - limit} more`}
            </button>
          )}
        </SidebarMenu>
      )}
    </div>
  );
}

interface AppSidebarProps {
  activePage: Page;
  onNavigate: (page: Page) => void;
  onOpenSettings: () => void;
  onOpenSearch: () => void;
  /** Starts a session in the open project, or asks for a project when none is open. */
  onNew: () => void;
  projects: Project[];
  sessions: Record<string, Session[]>;
  /** The workers this person may drive, as places; their sessions are in `sessions` under the place's id. */
  workers: { place: Project; online: boolean; available?: boolean; connection?: string }[];
  workerDiscovery?: { signedIn: boolean; loading: boolean; error: string; checked: boolean; onRefresh: () => void };
  activeProjectId: string | null;
  activeSessionId: string | null;
  onSelectProject: (project: Project) => void;
  onSelectSession: (session: Session, project: Project) => void;
  onNewSession: (project: Project) => void;
  onNewProject: () => void;
  onDeleteProject: (project: Project) => void;
  onDeleteSession: (session: Session, project: Project) => void;
  onRenameProject: (project: Project) => void;
  onRenameSession: (session: Session, project: Project) => void;
  /** Shown in the footer, e.g. the model in use. */
  footerDetail?: string;
}

export function AppSidebar({
  activePage,
  activeProjectId,
  onSelectProject,
  onNavigate,
  onOpenSettings,
  onOpenSearch,
  onNew,
  projects,
  sessions,
  workers,
  workerDiscovery,
  activeSessionId,
  onSelectSession,
  onNewSession,
  onNewProject,
  onDeleteProject,
  onDeleteSession,
  onRenameProject,
  onRenameSession,
  footerDetail,
}: AppSidebarProps) {
  const { isMobile, setOpenMobile } = useSidebar();
  const [collapsed, setCollapsed] = useState<string[]>(readCollapsed);
  useEffect(() => {
    try {
      localStorage.setItem(COLLAPSED_KEY, JSON.stringify(collapsed));
    } catch {
      /* keep in memory */
    }
  }, [collapsed]);

  function navigate(next: Page) {
    onNavigate(next);
    if (isMobile) setOpenMobile(false);
  }
  const toggle = (id: string) =>
    setCollapsed(current => (current.includes(id) ? current.filter(item => item !== id) : [...current, id]));

  function closeDrawer() {
    if (isMobile) setOpenMobile(false);
  }
  function action(run: () => void) {
    return () => { closeDrawer(); run(); };
  }
  const items: { label: string; icon: typeof Plus; onClick: () => void; page?: Page }[] = [
    { label: 'New session', icon: Plus, onClick: action(onNew) },
    { label: 'Search', icon: Search, onClick: action(onOpenSearch) },
    { label: 'Chats', icon: MessageSquare, page: 'home', onClick: () => navigate('home') },
    { label: 'Connectors', icon: Plug, page: 'connectors', onClick: () => navigate('connectors') },
    { label: 'Scheduled', icon: CalendarClock, page: 'schedules', onClick: () => navigate('schedules') },
    { label: 'Worker jobs', icon: Workflow, page: 'jobs', onClick: () => navigate('jobs') },
  ];

  return (
    <Sidebar collapsible="icon" aria-label="Main navigation" className="top-11 h-[calc(100svh-2.75rem)] border-r-0">
      <SidebarContent className="gap-0">
        <SidebarGroup className="pt-1 pb-2">
          <SidebarMenu className="gap-px">
            {items.map(item => (
              <SidebarMenuItem key={item.label}>
                <SidebarMenuButton tooltip={item.label} onClick={item.onClick} isActive={item.page === activePage} aria-current={item.page === activePage ? 'page' : undefined} className="h-8">
                  <item.icon aria-hidden="true" />
                  <span>{item.label}</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
            ))}
          </SidebarMenu>
        </SidebarGroup>
        <SidebarGroup className="pt-0 group-data-[collapsible=icon]:hidden">
          <div className="flex items-center justify-between gap-2 px-2 py-1">
            <p className="text-[11px] font-semibold tracking-wide text-sidebar-foreground/60 uppercase">Recent projects</p>
            <button type="button" aria-label="Add project" title="Add project" onClick={action(onNewProject)} className="rounded p-1 text-muted-foreground hover:bg-sidebar-accent hover:text-foreground focus-visible:outline-2">
              <FolderPlus className="size-4" aria-hidden="true" />
            </button>
          </div>
          {projects.length === 0 && <p className="px-2 py-2 text-xs text-muted-foreground">Add a folder to start working locally.</p>}
          {projects.map(project => (
            <ProjectGroup
              key={project.id}
              project={project}
              sessions={sessions[project.id] ?? []}
              open={!collapsed.includes(project.id)}
              onToggle={() => toggle(project.id)}
              activeSessionId={activeProjectId === project.id ? activeSessionId : null}
              active={activePage === 'home' && activeProjectId === project.id}
              onSelectProject={project => { closeDrawer(); onSelectProject(project); }}
              onSelectSession={(session, project) => { closeDrawer(); onSelectSession(session, project); }}
              onNewSession={project => { closeDrawer(); onNewSession(project); }}
              onDeleteProject={onDeleteProject}
              onDeleteSession={onDeleteSession}
              onRenameProject={onRenameProject}
              onRenameSession={onRenameSession}
            />
          ))}
        </SidebarGroup>
        {(workers.length > 0 || workerDiscovery?.signedIn) && (
          <SidebarGroup className="pt-0 group-data-[collapsible=icon]:hidden" aria-label="Workers">
            <div className="mt-3 flex items-center justify-between px-2 text-[11px] text-sidebar-foreground/60">
              <span className="font-semibold tracking-wide uppercase">Workers · {workers.filter(worker => worker.online).length}/{workers.length} online</span>
              {workerDiscovery && <button type="button" disabled={workerDiscovery.loading} onClick={workerDiscovery.onRefresh} aria-label="Refresh workers" title="Refresh workers" className="rounded p-1 hover:bg-sidebar-accent disabled:opacity-50"><RefreshCw className={`size-3.5 ${workerDiscovery.loading ? 'animate-spin motion-reduce:animate-none' : ''}`} aria-hidden="true" /></button>}
            </div>
            {workerDiscovery?.error && <p role="status" className="px-2 py-1 text-xs text-destructive" title={workerDiscovery.error}>Discovery failed. Showing last known list.</p>}
            {!workers.length && <p className="px-2 py-1 text-xs text-muted-foreground">{workerDiscovery?.loading ? 'Discovering workers…' : workerDiscovery?.error ? 'Refresh to retry' : workerDiscovery?.checked ? 'No authorized workers found' : 'Checking workers…'}</p>}
            {workers.map(({ place, online, available, connection }) => (
              <ProjectGroup
                key={place.id}
                project={place}
                worker={{ online, available, connection }}
                sessions={sessions[place.id] ?? []}
                open={!collapsed.includes(place.id)}
                onToggle={() => toggle(place.id)}
                activeSessionId={activeProjectId === place.id ? activeSessionId : null}
                active={activePage === 'home' && activeProjectId === place.id}
                onSelectProject={project => { closeDrawer(); onSelectProject(project); }}
                onSelectSession={(session, project) => { closeDrawer(); onSelectSession(session, project); }}
                onNewSession={project => { closeDrawer(); onNewSession(project); }}
                onDeleteProject={onDeleteProject}
                onDeleteSession={onDeleteSession}
                onRenameProject={onRenameProject}
                onRenameSession={onRenameSession}
              />
            ))}
          </SidebarGroup>
        )}
      </SidebarContent>

      <SidebarFooter className="border-t border-sidebar-border p-2">
        <div className="flex items-center justify-between gap-1 group-data-[collapsible=icon]:flex-col">
          <FooterIdentity detail={footerDetail} />
          <button
            type="button"
            aria-label="Settings"
            title="Settings"
            onClick={action(onOpenSettings)}
            className="rounded-md p-2 text-muted-foreground hover:bg-sidebar-accent hover:text-foreground"
          >
            <Settings className="size-4" aria-hidden="true" />
          </button>
        </div>
      </SidebarFooter>
      <SidebarRail aria-label="Toggle sidebar from edge" />
    </Sidebar>
  );
}

/** Who is using the app: the signed-in person and their department, else "Ant Code". */
function FooterIdentity({ detail }: { detail?: string | null }) {
  const profile = useCompany().status.profile;
  const name = profile?.name || profile?.username || profile?.email;
  const sub = profile?.department || profile?.title;
  const initials = name
    ? name
        .split(/\s+/)
        .filter(Boolean)
        .slice(0, 2)
        .map(w => [...w][0])
        .join('')
    : 'A';
  return (
    <div
      className="flex min-w-0 items-center gap-2 px-1 py-1 text-sm"
      title={name ? [name, sub, profile?.email].filter(Boolean).join('\n') : undefined}
    >
      <Avatar className="size-7 shrink-0">
        <AvatarFallback className="bg-muted text-xs font-medium uppercase text-foreground">{initials}</AvatarFallback>
      </Avatar>
      {name ? (
        <span className="flex min-w-0 flex-col leading-tight group-data-[collapsible=icon]:hidden">
          <span className="truncate font-medium">{name}</span>
          {sub && <span className="truncate text-xs text-muted-foreground">{sub}</span>}
        </span>
      ) : (
        <span className="min-w-0 truncate group-data-[collapsible=icon]:hidden">
          <span className="font-medium">Ant Code</span>
          {detail && <span className="text-muted-foreground"> · {detail}</span>}
        </span>
      )}
    </div>
  );
}
