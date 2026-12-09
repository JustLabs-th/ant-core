import { useEffect, useRef, useState } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { codex, samePath, useCodex, type Decision, type SlashCommand } from '@/lib/codex';
import { pickedSkill } from '@/lib/command-text';
import { AppSidebar, type Session } from '@/components/layout/app-sidebar';
import { NewProjectDialog, type Project } from '@/components/dialogs/new-project-dialog';
import { AppBar } from '@/components/layout/app-bar';
import { NoProject } from '@/components/layout/no-project';
import { ChatView } from '@/components/chat/chat-view';
import { ConnectorsPage } from '@/components/connectors/connectors-page';
import { SchedulesPage, type ScheduleFire } from '@/components/schedules/schedules-page';
import { WorkersPage } from '@/components/workers/workers-page';
import { listen } from '@tauri-apps/api/event';
import { refreshCompany, useCompany } from '@/lib/company';
import { SaveSkillDialog } from '@/components/dialogs/save-skill-dialog';
import { ConfirmDeleteDialog, type ItemTarget } from '@/components/dialogs/confirm-delete-dialog';
import { buildSkillDraft, type SkillDraft } from '@/lib/skills';
import { ModelSelector } from '@/components/chat/model-selector';
import { RenameDialog } from '@/components/dialogs/rename-dialog';
import { SearchDialog } from '@/components/dialogs/search-dialog';
import { SettingsDialog } from '@/components/dialogs/settings-dialog';
import { useEngineVersion } from '@/hooks/use-engine-version';
import { useTheme } from '@/hooks/use-theme';
import { RightPanel } from '@/components/panels/right-panel';
import { TerminalPanel } from '@/components/panels/terminal-panel';
import { SidebarInset, SidebarProvider, useSidebar } from '@/components/ui/sidebar';
import { ResizeHandle, usePanelWidth } from '@/components/layout/resize-handle';
import { TooltipProvider } from '@/components/ui/tooltip';
import { useModelChoice } from '@/hooks/use-model-choice';
import { usePageHistory } from '@/hooks/use-page-history';
import { usePanels } from '@/hooks/use-panels';
import { useProjects } from '@/hooks/use-projects';
import { useSearchShortcut } from '@/hooks/use-search-shortcut';
import { checkForUpdate, installUpdate, useUpdate } from '@/lib/updates';

/** The left sidebar's drag edge, hidden while the sidebar is collapsed. */
function LeftResize(props: { width: number; onResize: (w: number) => void; initial: number }) {
  const { state, isMobile } = useSidebar();
  if (state === 'collapsed' || isMobile) return null;
  return <ResizeHandle {...props} edge="right" label="Resize sidebar" />;
}

/** Checks for a new version a little after start; offers it in a small card until dismissed. */
function UpdateNotice() {
  const update = useUpdate();
  const [dismissed, setDismissed] = useState(false);
  useEffect(() => {
    // Shortly after start, then every 6 hours and when the window comes back after an hour away,
    // so an app left open all day still hears about a new version.
    let last = 0;
    const check = () => {
      last = Date.now();
      void checkForUpdate(true);
    };
    const timer = setTimeout(check, 5000);
    const every = setInterval(check, 6 * 60 * 60 * 1000);
    const onFocus = () => Date.now() - last > 60 * 60 * 1000 && check();
    window.addEventListener('focus', onFocus);
    return () => {
      clearTimeout(timer);
      clearInterval(every);
      window.removeEventListener('focus', onFocus);
    };
  }, []);
  if (dismissed || (update.status !== 'available' && update.status !== 'installing')) return null;
  return (
    <div role="status" className="fixed right-4 bottom-4 z-50 flex items-center gap-3 rounded-xl border bg-popover px-4 py-3 text-sm text-popover-foreground shadow-lg">
      <span>
        {update.status === 'available' ? `Ant Code ${update.update.version} is available` : 'Installing the update…'}
      </span>
      {update.status === 'available' && (
        <>
          <button type="button" onClick={() => void installUpdate()} className="rounded-md bg-primary px-3 py-1 text-primary-foreground hover:bg-primary/90">
            Install and restart
          </button>
          <button type="button" onClick={() => setDismissed(true)} className="text-muted-foreground hover:text-foreground">
            Later
          </button>
        </>
      )}
    </div>
  );
}

function connectionLabel(status: string) {
  if (status === 'ready') return 'Codex connected';
  if (status === 'connecting') return 'Connecting to Codex…';
  if (status === 'browser') return 'Open Ant Code to connect to Codex';
  return 'Codex disconnected';
}


export function App() {
  const engine = useCodex();
  const nav = usePageHistory();
  const panels = usePanels();
  const { projects, setProjects, activeProjectId, setActiveProjectId, activeProject } = useProjects(engine);
  const model = useModelChoice(engine.models, engine.defaultModel);
  const theme = useTheme();
  const engineVersion = useEngineVersion(engine.status === 'ready');
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const startingSession = useRef(false);

  // Dialogs and the thing each one is about.
  const [newProjectOpen, setNewProjectOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [skillDraft, setSkillDraft] = useState<SkillDraft | null>(null);
  const [pendingRename, setPendingRename] = useState<ItemTarget | null>(null);
  const [pendingDelete, setPendingDelete] = useState<ItemTarget | null>(null);

  useSearchShortcut(setSearchOpen);
  useEffect(() => {
    if (!isTauri()) return;
    // The models ant-queen allows change when the person signs in or an administrator edits their policies. The
    // engine learns that from refreshCompany, so ask it for the list again after each, and when the window comes back.
    const sync = () => void refreshCompany().then(() => codex.refreshModels());
    void codex.connect().then(sync).catch(() => {});
    window.addEventListener('focus', sync);
    return () => window.removeEventListener('focus', sync);
  }, []);
  const companyModels = useCompany().status.models?.join(',');
  useEffect(() => { void codex.refreshModels(); }, [companyModels]);

  // ant has no sign-in of its own: the API key lives in ~/.ant/settings.json.
  const needsSignIn = false;

  const messages = engine.messages;
  const sessions: Record<string, Session[]> = Object.fromEntries(
    projects.map(project => [
      project.id,
      Object.values(engine.threads)
        .filter(thread => samePath(thread.cwd, project.path))
        .sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
        .map(thread => ({
          id: thread.id,
          title: thread.name || thread.preview || 'New session',
          // What the sidebar marks: waiting for an approval, or working.
          status: (messages[thread.id] ?? []).some(m => m.confirmations?.some(c => c.state === 'requested'))
            ? ('approval' as const)
            : engine.running[thread.id]
              ? ('running' as const)
              : undefined,
        })),
    ]),
  );
  const activeSession =
    activeProject && activeSessionId
      ? ((sessions[activeProject.id] ?? []).find(item => item.id === activeSessionId) ?? null)
      : null;
  const activeRuns = (activeSessionId ? (messages[activeSessionId] ?? []) : []).flatMap(message => message.runs ?? []);
  const policyNotice = activeSessionId ? engine.threads[activeSessionId]?.companyPolicyNotice : undefined;
  const sessionRunning = !!(activeSessionId && engine.running[activeSessionId]);
  const connectorsPage = nav.page === 'connectors';
  const schedulesPage = nav.page === 'schedules';
  const workersPage = nav.page === 'workers';
  const sidePage = connectorsPage || schedulesPage || workersPage;

  function selectProject(project: Project) {
    setActiveProjectId(project.id);
    setActiveSessionId(null);
    nav.navigate('home');
  }
  function selectSession(item: Session, project: Project) {
    setActiveProjectId(project.id);
    setActiveSessionId(item.id);
    nav.navigate('home');
    void codex.resume(item.id).catch(codex.report);
  }
  async function startNewSession(project: Project) {
    if (startingSession.current) return;
    startingSession.current = true;
    try {
      const thread = await codex.start(project.path, project.prompt);
      setActiveProjectId(project.id);
      setActiveSessionId(thread.id);
      nav.navigate('home');
    } catch (error) {
      codex.report(error);
    } finally {
      startingSession.current = false;
    }
  }
  function createProject(project: Project) {
    setProjects(current => [project, ...current]);
    setActiveProjectId(project.id);
    setActiveSessionId(null);
    nav.navigate('home');
  }
  async function confirmDelete() {
    if (!pendingDelete) return;
    try {
      if (pendingDelete.kind === 'project') {
        const remaining = projects.filter(item => item.id !== pendingDelete.project.id);
        setProjects(remaining);
        if (activeProjectId === pendingDelete.project.id) {
          setActiveProjectId(remaining[0]?.id || null);
          setActiveSessionId(null);
        }
      } else {
        await codex.archive(pendingDelete.session.id);
        if (activeSessionId === pendingDelete.session.id) setActiveSessionId(null);
      }
      setPendingDelete(null);
    } catch (error) {
      codex.report(error);
    }
  }
  async function renamePending(name: string) {
    if (!pendingRename) return;
    try {
      if (pendingRename.kind === 'project') {
        const id = pendingRename.project.id;
        setProjects(current => current.map(item => (item.id === id ? { ...item, name } : item)));
      } else {
        await codex.rename(pendingRename.session.id, name);
      }
    } catch (error) {
      codex.report(error);
    }
  }
  // Commands the app runs itself; everything else after `/` goes to the engine.
  const appCommands: SlashCommand[] = [
    { name: 'clear', description: 'Start a new session in this project', kind: 'app' },
    { name: 'compact', description: 'Summarize the session so far to free context', kind: 'app' },
  ];
  const [engineCommands, setEngineCommands] = useState<SlashCommand[]>([]);
  const projectPath = activeProject?.path || '';
  useEffect(() => {
    if (!projectPath || engine.status !== 'ready') return setEngineCommands([]);
    let live = true;
    codex.commands(projectPath).then(list => live && setEngineCommands(list), () => live && setEngineCommands([]));
    return () => {
      live = false;
    };
  }, [projectPath, engine.status, activeSessionId]);
  const slashCommands = [...appCommands, ...engineCommands.filter(c => !appCommands.some(a => a.name === c.name))];

  /** Runs an app command; false when `text` is not one. */
  function runAppCommand(text: string): boolean {
    const [, name = ''] = /^\/(\S+)/.exec(text.trim()) || [];
    switch (name) {
      case 'clear':
        if (activeProject) void startNewSession(activeProject);
        return true;
      case 'compact':
        if (activeSessionId) void codex.compact(activeSessionId).catch(codex.report);
        else codex.report('Nothing to compact yet: start a session first');
        return true;
      default:
        return false;
    }
  }

  // A scheduled task is due: run it in a new session of its project, like a typed message.
  const runScheduled = useRef<(s: ScheduleFire) => Promise<void>>(async () => {});
  runScheduled.current = async (s: ScheduleFire) => {
    try {
      const project = projects.find(p => samePath(p.path, s.cwd));
      const thread = await codex.start(s.cwd, project?.prompt || '');
      await codex.rename(thread.id, `${s.name} · ${new Date().toLocaleString([], { dateStyle: 'short', timeStyle: 'short' })}`).catch(() => {});
      await codex.send(thread.id, s.prompt, [], model.modelId, model.effort);
    } catch (error) {
      codex.report(`Scheduled task ${s.name} could not start: ${String(error)}`);
    }
  };
  useEffect(() => {
    if (!isTauri()) return;
    const off = listen<ScheduleFire>('schedule-fire', event => void runScheduled.current(event.payload));
    return () => {
      void off.then(stop => stop());
    };
  }, []);

  async function sendMessage(text: string, files: File[]) {
    if (!activeProject || needsSignIn) return false;
    if (runAppCommand(text)) return true;
    try {
      let id = activeSessionId;
      if (!id) {
        const thread = await codex.start(activeProject.path, activeProject.prompt);
        id = thread.id;
        setActiveSessionId(id);
      }
      await codex.send(id, text, files, model.modelId, model.effort, pickedSkill(text, engineCommands));
      return true;
    } catch (error) {
      codex.report(error);
      return false;
    }
  }
  function resolveConfirmation(_messageId: string, confirmationId: string, decision: Decision, answer?: string) {
    void codex.respond(confirmationId, decision, answer).catch(codex.report);
  }
  const [draft, setDraft] = useState<{ text: string; key: number } | null>(null);
  const reconnect = () => {
    void codex.connect().catch(codex.report);
  };
  const [leftWidth, setLeftWidth, leftInitial] = usePanelWidth('ant.width.left.v1', 256, 200, 480);
  const [rightWidth, setRightWidth, rightInitial] = usePanelWidth('ant.width.right.v1', 320, 260, 640);
  // The side panel only describes a project, so with none open it stays hidden; the user's choice is kept for later.
  const rightPanelShown = activeProject !== null && panels.rightPanelOpen;

  return (
    <TooltipProvider>
      <UpdateNotice />
      <SidebarProvider className="h-svh min-h-0 flex-col overflow-hidden" style={{ '--sidebar-width': `${leftWidth}px` } as React.CSSProperties}>
        <AppBar
          onNewProject={() => setNewProjectOpen(true)}
          canCreateSession={activeProject !== null && engine.status === 'ready' && !needsSignIn}
          canGoBack={nav.canGoBack}
          canGoForward={nav.canGoForward}
          onBack={nav.goBack}
          onForward={nav.goForward}
          onNewSession={() => activeProject && startNewSession(activeProject)}
          onOpenSettings={() => setSettingsOpen(true)}
          onOpenSearch={() => setSearchOpen(true)}
          terminalOpen={panels.terminalOpen}
          onToggleTerminal={panels.toggleTerminal}
          rightPanelOpen={rightPanelShown}
          onToggleRightPanel={activeProject ? panels.toggleRightPanel : null}
          onOpenPreview={activeProject ? panels.openPreview : null}
          projectPath={activeProject?.path || null}
          onDeleteProject={activeProject ? () => setPendingDelete({ kind: 'project', project: activeProject }) : null}
          onRenameProject={activeProject ? () => setPendingRename({ kind: 'project', project: activeProject }) : null}
          onSaveAsSkill={
            activeSession && (messages[activeSession.id]?.length ?? 0) > 0
              ? () => setSkillDraft(buildSkillDraft(activeSession.title, messages[activeSession.id] ?? []))
              : null
          }
        />
        <div className="flex min-h-0 flex-1">
          <AppSidebar
            onNavigate={nav.navigate}
            onOpenSettings={() => setSettingsOpen(true)}
            onOpenSearch={() => setSearchOpen(true)}
            onNew={() => (activeProject ? void startNewSession(activeProject) : setNewProjectOpen(true))}
            footerDetail={engine.models.find(m => m.id === model.modelId)?.name || model.modelId || undefined}
            projects={projects}
            sessions={sessions}
            activeProjectId={activeProjectId}
            activeSessionId={activeSessionId}
            onSelectProject={selectProject}
            onSelectSession={selectSession}
            onNewSession={startNewSession}
            onNewProject={() => setNewProjectOpen(true)}
            onDeleteProject={project => setPendingDelete({ kind: 'project', project })}
            onDeleteSession={(session, project) => setPendingDelete({ kind: 'session', session, project })}
            onRenameProject={project => setPendingRename({ kind: 'project', project })}
            onRenameSession={(session, project) => setPendingRename({ kind: 'session', session, project })}
          />
          <LeftResize width={leftWidth} onResize={setLeftWidth} initial={leftInitial} />
          <SidebarInset className="min-h-0 min-w-0">
            {!activeProject && engine.error && (
              <div role="alert" className="border-b px-5 py-3 text-sm text-destructive">
                {engine.error}
                <button className="ml-3 underline" onClick={reconnect}>
                  Reconnect
                </button>
              </div>
            )}
            <div className="flex min-h-0 min-w-0 flex-1">
              <main className="flex min-h-0 min-w-0 flex-1 flex-col" aria-labelledby="page-title">
                {connectorsPage ? (
                  <ConnectorsPage engineReady={engine.status === 'ready'} cwd={activeProject?.path || undefined} />
                ) : schedulesPage ? (
                  <SchedulesPage projects={projects} defaultCwd={activeProject?.path} />
                ) : workersPage ? (
                  <WorkersPage />
                ) : activeProject ? (
                  <ChatView
                    title={activeSession?.title ?? activeProject.name}
                    subtitle={policyNotice || (activeSession ? undefined : activeProject.path || undefined)}
                    detail={
                      activeSession ? `Session in project ${activeProject.name}` : activeProject.prompt || undefined
                    }
                    messages={activeSession ? (messages[activeSession.id] ?? []) : []}
                    onSend={sendMessage}
                    onResolveConfirmation={resolveConfirmation}
                    commands={slashCommands}
                    draft={draft}
                    running={sessionRunning}
                    loading={!!(activeSessionId && engine.loading[activeSessionId])}
                    onStop={() => {
                      if (activeSessionId) void codex.stop(activeSessionId).catch(codex.report);
                    }}
                    connection={{
                      status: needsSignIn ? 'signed-out' : engine.status,
                      error: engine.error,
                      label: connectionLabel(engine.status),
                      onReconnect: reconnect,
                      onDismiss: codex.clearError,
                    }}
                    controls={
                      <div className="flex items-center gap-1">
                      <ModelSelector
                        models={needsSignIn ? [] : engine.models}
                        disabled={needsSignIn || engine.status !== 'ready' || sessionRunning}
                        modelId={model.modelId}
                        effort={model.effort}
                        onModelChange={model.chooseModel}
                        onEffortChange={model.setEffort}
                      />
                      </div>
                    }
                  />
                ) : (
                  <NoProject onCreate={() => setNewProjectOpen(true)} />
                )}
              </main>
              {!sidePage && rightPanelShown && (
                <ResizeHandle width={rightWidth} onResize={setRightWidth} initial={rightInitial} edge="left" label="Resize side panel" />
              )}
              {!sidePage && rightPanelShown && (
                <RightPanel
                  width={rightWidth}
                  preview={panels.previewOpen}
                  onClose={panels.closeRightPanel}
                  project={activeProject}
                  runs={activeRuns}
                  threadId={activeSessionId}
                  running={sessionRunning}
                />
              )}
            </div>
            {!sidePage && panels.terminalOpen && <TerminalPanel runs={activeRuns} onClose={panels.closeTerminal} />}
          </SidebarInset>
        </div>

        {pendingRename && (
          <RenameDialog
            kind={pendingRename.kind}
            initialName={pendingRename.kind === 'project' ? pendingRename.project.name : pendingRename.session.title}
            onSubmit={renamePending}
            onClose={() => setPendingRename(null)}
          />
        )}
        {skillDraft && activeProject && (
          <SaveSkillDialog
            draft={skillDraft}
            projectName={activeProject.name}
            projectPath={activeProject.path || null}
            onClose={() => setSkillDraft(null)}
          />
        )}
        <SearchDialog
          open={searchOpen}
          onOpenChange={setSearchOpen}
          projects={projects}
          sessions={sessions}
          onSelectProject={selectProject}
          onSelectSession={selectSession}
        />
        <SettingsDialog
          open={settingsOpen}
          onOpenChange={setSettingsOpen}
          theme={theme.mode}
          onSetTheme={theme.choose}
          engineVersion={engineVersion}
          onEngineChanged={() => void codex.restart().catch(codex.report)}
          projectPath={activeProject?.path || undefined}
          project={activeProject}
          onDraft={text => {
            setDraft({ text, key: Date.now() });
            setSettingsOpen(false);
          }}
        />
        <NewProjectDialog open={newProjectOpen} onOpenChange={setNewProjectOpen} onCreate={createProject} />
        <ConfirmDeleteDialog target={pendingDelete} onCancel={() => setPendingDelete(null)} onConfirm={confirmDelete} />
      </SidebarProvider>
    </TooltipProvider>
  );
}
