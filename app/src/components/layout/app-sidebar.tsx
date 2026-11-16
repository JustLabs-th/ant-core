import { useEffect, useState } from 'react';
import { useCompany } from '@/lib/company';
import {
  CalendarClock,
  ChevronDown,
  ChevronRight,
  Ellipsis,
  FolderPlus,
  Loader2,
  Pencil,
  Plug,
  Plus,
  Search,
  Settings,
  Trash2,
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

export type Page = 'home' | 'connectors' | 'schedules';

export interface Session {
  id: string;
  title: string;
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
      <span className="flex size-3.5 shrink-0 items-center justify-center" aria-label="Waiting for your approval" title="Waiting for your approval">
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
  onSelectSession: (session: Session, project: Project) => void;
  onNewSession: (project: Project) => void;
  onDeleteProject: (project: Project) => void;
  onDeleteSession: (session: Session, project: Project) => void;
  onRenameProject: (project: Project) => void;
  onRenameSession: (session: Session, project: Project) => void;
}

/** One project: a small muted header that folds, then its sessions as plain rows. */
function ProjectGroup({
  project,
  sessions,
  open,
  onToggle,
  activeSessionId,
  onSelectSession,
  onNewSession,
  onDeleteProject,
  onDeleteSession,
  onRenameProject,
  onRenameSession,
}: ProjectGroupProps) {
  const [expanded, setExpanded] = useState(false);
  // Always show the open session, even when it is past the first few.
  const activeIndex = sessions.findIndex(s => s.id === activeSessionId);
  const limit = Math.max(VISIBLE_SESSIONS, activeIndex + 1);
  const visible = expanded ? sessions : sessions.slice(0, limit);
  const busy = sessions.find(s => s.status === 'approval')?.status ?? sessions.find(s => s.status === 'running')?.status;

  return (
    <div className="mt-3 first:mt-1">
      <div className="group/project flex h-7 items-center gap-1 pr-1 pl-2">
        <button
          type="button"
          aria-expanded={open}
          onClick={onToggle}
          title={project.path || project.name}
          className="flex min-w-0 items-center gap-1 text-xs font-medium text-sidebar-foreground/60 hover:text-sidebar-foreground"
        >
          <span className="truncate">{project.name}</span>
          {open ? (
            <ChevronDown className="size-3.5 shrink-0" aria-hidden="true" />
          ) : (
            <ChevronRight className="size-3.5 shrink-0" aria-hidden="true" />
          )}
        </button>
        {/* A folded project still says when something in it needs attention. */}
        {!open && <StatusMark status={busy} />}
        <div className="ml-auto flex items-center opacity-0 group-hover/project:opacity-100 focus-within:opacity-100">
          <button
            type="button"
            aria-label={`New session in ${project.name}`}
            title="New session"
            onClick={() => onNewSession(project)}
            className="rounded p-1 text-muted-foreground hover:bg-sidebar-accent hover:text-foreground"
          >
            <Plus className="size-3.5" aria-hidden="true" />
          </button>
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
        </div>
      </div>
      {open && (
        <SidebarMenu className="gap-px">
          {visible.map(session => (
            <SidebarMenuItem key={session.id} className="group/session" data-session-id={session.id}>
              <SidebarMenuButton
                isActive={session.id === activeSessionId}
                onClick={() => onSelectSession(session, project)}
                className="h-8 pr-8 font-normal data-active:font-normal"
              >
                <span className="truncate">{session.title}</span>
              </SidebarMenuButton>
              <div className="absolute top-1/2 right-1.5 flex -translate-y-1/2 items-center">
                {/* The status mark gives way to the menu while the pointer is on the row. */}
                <span className="group-hover/session:hidden group-focus-within/session:hidden">
                  <StatusMark status={session.status} />
                </span>
                <DropdownMenu>
                  <DropdownMenuTrigger
                    render={
                      <button
                        type="button"
                        aria-label={`More options for ${session.title}`}
                        className="hidden rounded p-1 text-muted-foreground group-hover/session:block group-focus-within/session:block hover:bg-sidebar-accent hover:text-foreground aria-expanded:block"
                      />
                    }
                  >
                    <Ellipsis className="size-3.5" aria-hidden="true" />
                  </DropdownMenuTrigger>
                  <DropdownMenuContent align="start" className="w-40">
                    <DropdownMenuItem onClick={() => window.setTimeout(() => onRenameSession(session, project), 0)}>
                      <Pencil aria-hidden="true" />
                      Rename
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      className="text-destructive focus:text-destructive"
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
              onClick={() => onNewSession(project)}
              className="px-2 py-1.5 text-left text-sm text-muted-foreground hover:text-foreground"
            >
              Start a session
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
  onNavigate: (page: Page) => void;
  onOpenSettings: () => void;
  onOpenSearch: () => void;
  /** Starts a session in the open project, or asks for a project when none is open. */
  onNew: () => void;
  projects: Project[];
  sessions: Record<string, Session[]>;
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
  onNavigate,
  onOpenSettings,
  onOpenSearch,
  onNew,
  projects,
  sessions,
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

  const items = [
    { label: 'New', icon: Plus, onClick: onNew },
    { label: 'Search', icon: Search, onClick: onOpenSearch },
    { label: 'Add project', icon: FolderPlus, onClick: onNewProject },
    { label: 'Connectors', icon: Plug, onClick: () => navigate('connectors') },
    { label: 'Scheduled', icon: CalendarClock, onClick: () => navigate('schedules') },
  ];

  return (
    <Sidebar collapsible="icon" aria-label="Main navigation" className="top-11 h-[calc(100svh-2.75rem)] border-r-0">
      <SidebarContent className="gap-0">
        <SidebarGroup className="pt-1 pb-2">
          <SidebarMenu className="gap-px">
            {items.map(item => (
              <SidebarMenuItem key={item.label}>
                <SidebarMenuButton tooltip={item.label} onClick={item.onClick} className="h-8">
                  <item.icon aria-hidden="true" />
                  <span>{item.label}</span>
                </SidebarMenuButton>
              </SidebarMenuItem>
            ))}
          </SidebarMenu>
        </SidebarGroup>
        <SidebarGroup className="pt-0 group-data-[collapsible=icon]:hidden">
          {projects.length === 0 ? (
            <p className="px-2 py-2 text-xs leading-relaxed text-muted-foreground">
              No projects yet. Choose Add project to pick a folder.
            </p>
          ) : (
            projects.map(project => (
              <ProjectGroup
                key={project.id}
                project={project}
                sessions={sessions[project.id] ?? []}
                open={!collapsed.includes(project.id)}
                onToggle={() => toggle(project.id)}
                activeSessionId={activeSessionId}
                onSelectSession={onSelectSession}
                onNewSession={onNewSession}
                onDeleteProject={onDeleteProject}
                onDeleteSession={onDeleteSession}
                onRenameProject={onRenameProject}
                onRenameSession={onRenameSession}
              />
            ))
          )}
        </SidebarGroup>
      </SidebarContent>

      <SidebarFooter className="border-t border-sidebar-border p-2">
        <div className="flex items-center justify-between gap-1 group-data-[collapsible=icon]:flex-col">
          <FooterIdentity detail={footerDetail} />
          <button
            type="button"
            aria-label="Settings"
            title="Settings"
            onClick={onOpenSettings}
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

/** Who is using the app: the signed-in person and their department in the Enterprise build, else "Ant Code". */
function FooterIdentity({ detail }: { detail?: string | null }) {
  const profile = useCompany().status.profile;
  const name = profile?.name || profile?.username || profile?.email;
  const sub = profile?.department || profile?.title;
  const initials = name
    ? name.split(/\s+/).filter(Boolean).slice(0, 2).map(w => [...w][0]).join('')
    : 'A';
  return (
    <div className="flex min-w-0 items-center gap-2 px-1 py-1 text-sm" title={name ? [name, sub, profile?.email].filter(Boolean).join('\n') : undefined}>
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
