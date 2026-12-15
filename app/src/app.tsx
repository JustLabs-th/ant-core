import { useEffect, useRef, useState } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { codex, samePath, useCodex, type CodexClient, type Decision, type SlashCommand } from '@/lib/codex';
import { placeOf, useWorkerClient, useWorkers, useWorkerSnapshots, workerClient, workerOf } from '@/lib/worker-places';
import { pickedSkill } from '@/lib/command-text';
import { AppSidebar, type Session } from '@/components/layout/app-sidebar';
import { NewProjectDialog, type Project } from '@/components/dialogs/new-project-dialog';
import { AppBar } from '@/components/layout/app-bar';
import { NotificationCenter } from '@/components/layout/notification-center';
import { ErrorNotice } from '@/components/layout/error-notice';
import { markNotificationsRead, useNotifications } from '@/lib/notifications';
import { NoProject } from '@/components/layout/no-project';
import { ChatView } from '@/components/chat/chat-view';
import { ConnectorsPage } from '@/components/connectors/connectors-page';
import { SchedulesPage, type ScheduleFire } from '@/components/schedules/schedules-page';
import { JobsPage } from '@/components/jobs/jobs-page';
import { listen } from '@tauri-apps/api/event';
import { refreshCompany, useCompany } from '@/lib/company';
import { SaveSkillDialog } from '@/components/dialogs/save-skill-dialog';
import { ConfirmDeleteDialog, type ItemTarget } from '@/components/dialogs/confirm-delete-dialog';
import { buildSkillDraft, type SkillDraft } from '@/lib/skills';
import { ModelSelector } from '@/components/chat/model-selector';
import { ContextIndicator } from '@/components/chat/context-indicator';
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
import { useIsMobile } from '@/hooks/use-mobile';
import { promoteRecentProject } from '@/lib/workspace';
import { workerAvailable, workerDisplayState } from '@/lib/worker-state';
import { WorkerConnection } from '@/components/chat/worker-connection';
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

function workerConnectionLabel(status: string, worker: string) {
  if (status === 'ready') return `Connected to worker ${worker}`;
  if (status === 'connecting') return `Connecting to worker ${worker}…`;
  return `Not connected to worker ${worker}`;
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
  const compact = useIsMobile();
  const panels = usePanels(compact);
  const { projects, setProjects, activeProjectId, setActiveProjectId, activeProject } = useProjects(engine);
  const localModel = useModelChoice(engine.models, engine.defaultModel);
  const theme = useTheme();
  const engineVersion = useEngineVersion(engine.status === 'ready');
  const [activeSessionId, setActiveSessionId] = useState<string | null>(null);
  const [chatEpoch, setChatEpoch] = useState(0);
  const chatEpochRef = useRef(0);
  const [draft, setDraft] = useState<{ text: string; key: number } | null>(null);
  function resetChatView() {
    chatEpochRef.current++;
    setChatEpoch(chatEpochRef.current);
    setDraft(null);
  }
  // A worker opened as a place (ant-queen docs/workers-in-drones.md): its chats run there, through its own client.
  const [activeWorker, setActiveWorker] = useState<string | null>(null);
  const startingSession = useRef(false);

  // Dialogs and the thing each one is about.
  const [newProjectOpen, setNewProjectOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [notificationsOpen, setNotificationsOpen] = useState(false);
  const notifications = useNotifications();
  const unreadNotifications = notifications.filter(item => !item.read).length;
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
  const companyStatus = useCompany().status;
  const companyModels = companyStatus.models?.join(',');
  const discovery = useWorkers(!!companyStatus.signedIn);
  const workers = discovery.workers;
  const canUseWorker = (id: string) => workerAvailable(workers.find(worker => worker.id === id), !!companyStatus.signedIn, discovery.error);
  const workerSnapshots = useWorkerSnapshots(workers.map(w => w.id));
  // A worker's past chats are listed as soon as it is online, so the sidebar shows them without opening it.
  const onlineWorkers = workers.filter(w => canUseWorker(w.id)).map(w => w.id).join(',');
  useEffect(() => {
    for (const id of onlineWorkers.split(',').filter(Boolean)) void workerClient(id).loadProject('').catch(() => {});
  }, [onlineWorkers]);
  const workerChat = useWorkerClient(activeWorker);
  /** The client a place's chats go through: its worker's, or this computer's Codex. */
  const clientOf = (project: Project | null | undefined): CodexClient => {
    const worker = workerOf(project);
    return worker ? workerClient(worker) : codex;
  };
  const openWorker = workers.find(w => w.id === activeWorker) ?? null;
  /** The place the chat shows: the open worker, else the open project. */
  const activePlace = activeWorker ? (openWorker ? placeOf(openWorker) : null) : activeProject;
  // Never route a missing/removed worker's actions to the local engine.
  const client = activeWorker ? workerClient(activeWorker) : codex;
  /** The chat's snapshot: the open worker's client, or this computer's. */
  const chat = workerChat ?? engine;
  const remoteModel = useModelChoice(activeWorker ? chat.models : [], activeWorker ? chat.defaultModel : '', activeWorker ? `worker:${activeWorker}` : 'none');
  const model = activeWorker ? remoteModel : localModel;
  const remoteAvailable = !activeWorker || canUseWorker(activeWorker);
  const remoteState = workerDisplayState(openWorker ?? undefined, !!companyStatus.signedIn, discovery.error, discovery.checked, chat.status);
  useEffect(() => { void codex.refreshModels(); }, [companyModels]);

  // ant has no sign-in of its own: the API key lives in ~/.ant/settings.json.
  const needsSignIn = false;

  const messages = chat.messages;
  /** The sidebar's rows for some threads of one client. */
  const rows = (snapshot: typeof engine, threads: typeof engine.threads[string][]): Session[] =>
    threads
      .sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
      .map(thread => ({
        id: thread.id,
        title: thread.name || thread.preview || 'New session',
        updatedAt: thread.updatedAt || 0,
        // What the sidebar marks: waiting for an approval, or working.
        status: (snapshot.messages[thread.id] ?? []).some(m => m.confirmations?.some(c => c.state === 'requested'))
          ? ('approval' as const)
          : snapshot.running[thread.id]
            ? ('running' as const)
            : undefined,
      }));
  const sessions: Record<string, Session[]> = Object.fromEntries([
    ...projects.map(project => [
      project.id,
      rows(engine, Object.values(engine.threads).filter(thread => samePath(thread.cwd, project.path))),
    ]),
    // On a worker every thread is the person's own, in their Codex home there.
    ...workers.map(worker => {
      const snapshot = workerSnapshots[worker.id];
      return [placeOf(worker).id, snapshot ? rows(snapshot, Object.values(snapshot.threads)) : []];
    }),
  ]);
  const activeSession =
    activePlace && activeSessionId
      ? ((sessions[activePlace.id] ?? []).find(item => item.id === activeSessionId) ?? null)
      : null;
  const activeRuns = (activeSessionId ? (messages[activeSessionId] ?? []) : []).flatMap(message => message.runs ?? []);
  const policyNotice = activeSessionId ? chat.threads[activeSessionId]?.companyPolicyNotice : undefined;
  const sessionRunning = !!(activeSessionId && chat.running[activeSessionId]);
  const connectorsPage = nav.page === 'connectors';
  const schedulesPage = nav.page === 'schedules';
  const jobsPage = nav.page === 'jobs';
  const sidePage = connectorsPage || schedulesPage || jobsPage;

  /** Opens `project`: a folder on this computer, or a worker. */
  function openPlace(project: Project) {
    resetChatView();
    const worker = workerOf(project);
    setActiveWorker(worker);
    if (!worker) {
      setActiveProjectId(project.id);
      setProjects(current => promoteRecentProject(current, project.id));
    }
  }
  function selectProject(project: Project) {
    openPlace(project);
    setActiveSessionId(null);
    nav.navigate('home');
  }
  function selectSession(item: Session, project: Project) {
    openPlace(project);
    setActiveSessionId(item.id);
    nav.navigate('home');
    const place = clientOf(project);
    const worker = workerOf(project);
    if (!worker || canUseWorker(worker)) void place.resume(item.id).catch(place.report);
  }
  async function startNewSession(project: Project) {
    const worker = workerOf(project);
    if (startingSession.current || (worker && !canUseWorker(worker))) return;
    const epoch = chatEpochRef.current;
    startingSession.current = true;
    const place = clientOf(project);
    try {
      const thread = await place.start(project.path, project.prompt);
      if (epoch !== chatEpochRef.current) return;
      openPlace(project);
      setActiveSessionId(thread.id);
      nav.navigate('home');
    } catch (error) {
      place.report(error);
      if (epoch === chatEpochRef.current && activePlace?.id !== project.id) { openPlace(project); setActiveSessionId(null); nav.navigate('home'); }
    } finally {
      startingSession.current = false;
    }
  }
  function createProject(project: Project) {
    setProjects(current => [project, ...current]);
    openPlace(project);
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
          if (!activeWorker) { resetChatView(); setActiveSessionId(null); }
        }
      } else {
        const worker = workerOf(pendingDelete.project);
        if (worker && !canUseWorker(worker)) throw new Error('Worker is unavailable. Refresh and try again.');
        await clientOf(pendingDelete.project).archive(pendingDelete.session.id);
        if (activePlace?.id === pendingDelete.project.id && activeSessionId === pendingDelete.session.id) { resetChatView(); setActiveSessionId(null); }
      }
      setPendingDelete(null);
    } catch (error) {
      clientOf(pendingDelete.project).report(error);
    }
  }
  async function renamePending(name: string) {
    if (!pendingRename) return;
    try {
      if (pendingRename.kind === 'project') {
        const id = pendingRename.project.id;
        setProjects(current => current.map(item => (item.id === id ? { ...item, name } : item)));
      } else {
        const worker = workerOf(pendingRename.project);
        if (worker && !canUseWorker(worker)) throw new Error('Worker is unavailable. Refresh and try again.');
        await clientOf(pendingRename.project).rename(pendingRename.session.id, name);
      }
    } catch (error) {
      clientOf(pendingRename.project).report(error);
    }
  }
  // Commands the app runs itself; everything else after `/` goes to the engine. A worker's chat has no folder here
  // to list commands from, and a session there may not compact.
  const appCommands: SlashCommand[] = [
    { name: 'clear', description: 'Start a new session in this project', kind: 'app' },
    ...(activeWorker ? [] : [{ name: 'compact', description: 'Summarize the session so far to free context', kind: 'app' } as const]),
  ];
  const [commandCatalog, setCommandCatalog] = useState<{ path: string; commands: SlashCommand[] } | null>(null);
  const [skillRevision, setSkillRevision] = useState(0);
  const projectPath = activeWorker ? '' : activeProject?.path || '';
  useEffect(() => {
    if (!projectPath || engine.status !== 'ready') { setCommandCatalog(null); return; }
    let live = true;
    codex.commands(projectPath).then(list => live && setCommandCatalog({ path: projectPath, commands: list }), () => live && setCommandCatalog(null));
    return () => {
      live = false;
    };
  }, [projectPath, engine.status, activeSessionId, skillRevision]);
  const engineCommands = projectPath && engine.status === 'ready' && commandCatalog?.path === projectPath ? commandCatalog.commands : [];
  const slashCommands = [...appCommands, ...engineCommands.filter(c => !appCommands.some(a => a.name === c.name))];

  /** Runs an app command; false when `text` is not one. */
  function runAppCommand(text: string): boolean {
    const [, name = ''] = /^\/(\S+)/.exec(text.trim()) || [];
    switch (name) {
      case 'clear':
        if (activePlace) void startNewSession(activePlace);
        return true;
      case 'compact':
        if (activeWorker) return false;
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
      await codex.send(thread.id, s.prompt, [], localModel.modelId, localModel.effort);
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
    if (!activePlace || needsSignIn || !remoteAvailable) return false;
    if (runAppCommand(text)) return true;
    const epoch = chatEpochRef.current;
    try {
      let id = activeSessionId;
      if (!id) {
        const thread = await client.start(activePlace.path, activePlace.prompt);
        id = thread.id;
        if (epoch === chatEpochRef.current) setActiveSessionId(id);
      }
      await client.send(id, text, files, model.modelId, model.effort, pickedSkill(text, engineCommands));
      return true;
    } catch (error) {
      client.report(error);
      return false;
    }
  }
  async function resolveConfirmation(messageId: string, confirmationId: string, decision: Decision, answer?: string) {
    if (!remoteAvailable) throw new Error('Worker is unavailable. Reconnect before responding.');
    await client.respond(confirmationId, decision, answer, { threadId: activeSessionId, messageId });
  }
  const [recovering, setRecovering] = useState(false);
  const recoveryLock = useRef(false);
  const reconnect = async () => {
    if (recoveryLock.current) return;
    if (activeWorker && !remoteAvailable) { discovery.refresh(); return; }
    recoveryLock.current = true;
    setRecovering(true);
    const target = client;
    const threadId = activeSessionId;
    try {
      await target.connect();
      if (activeWorker) await target.loadProject('');
      if (threadId) await target.resume(threadId);
      target.clearError();
    } catch (error) {
      target.report(error);
    } finally {
      recoveryLock.current = false;
      setRecovering(false);
    }
  };
  const [leftWidth, setLeftWidth, leftInitial] = usePanelWidth('ant.width.left.v1', 256, 200, 480);
  const [rightWidth, setRightWidth, rightInitial] = usePanelWidth('ant.width.right.v1', 320, 260, 640);
  // The side panel only describes a project, so with none open it stays hidden; the user's choice is kept for later.
  // A worker's chat has no folder here to show, run a terminal in or preview.
  const localProject = activeWorker ? null : activeProject;
  const rightPanelShown = !sidePage && localProject !== null && panels.rightPanelOpen;
  const localToolsAvailable = !sidePage && localProject !== null;

  return (
    <TooltipProvider>
      <UpdateNotice />
      <SidebarProvider className="h-svh min-h-0 flex-col overflow-hidden" style={{ '--sidebar-width': `${leftWidth}px` } as React.CSSProperties}>
        <AppBar
          onNewProject={() => setNewProjectOpen(true)}
          unreadNotifications={unreadNotifications}
          onOpenNotifications={() => { markNotificationsRead(); setNotificationsOpen(true); }}
          canCreateSession={activePlace !== null && remoteAvailable && (activeWorker !== null || engine.status === 'ready') && !needsSignIn}
          canGoBack={nav.canGoBack}
          canGoForward={nav.canGoForward}
          onBack={nav.goBack}
          onForward={nav.goForward}
          onNewSession={() => activePlace && startNewSession(activePlace)}
          onOpenSettings={() => setSettingsOpen(true)}
          onOpenSearch={() => setSearchOpen(true)}
          terminalOpen={localToolsAvailable && panels.terminalOpen}
          onToggleTerminal={localToolsAvailable ? panels.toggleTerminal : null}
          rightPanelOpen={rightPanelShown}
          onToggleRightPanel={localToolsAvailable ? panels.toggleRightPanel : null}
          onOpenPreview={localToolsAvailable ? panels.openPreview : null}
          projectPath={localToolsAvailable ? localProject?.path || null : null}
          onDeleteProject={localToolsAvailable && localProject ? () => setPendingDelete({ kind: 'project', project: localProject }) : null}
          onRenameProject={localToolsAvailable && localProject ? () => setPendingRename({ kind: 'project', project: localProject }) : null}
          onSaveAsSkill={
            localToolsAvailable && localProject && activeSession && (messages[activeSession.id]?.length ?? 0) > 0
              ? () => setSkillDraft(buildSkillDraft(activeSession.title, messages[activeSession.id] ?? []))
              : null
          }
        />
        <div className="flex min-h-0 flex-1">
          <AppSidebar
            activePage={nav.page}
            onNavigate={nav.navigate}
            onOpenSettings={() => setSettingsOpen(true)}
            onOpenSearch={() => setSearchOpen(true)}
            onNew={() => { if (activePlace) void startNewSession(activePlace); else if (!activeWorker) setNewProjectOpen(true); }}
            footerDetail={chat.models.find(m => m.id === model.modelId)?.name || model.modelId || undefined}
            projects={projects}
            sessions={sessions}
            workers={workers.map(worker => ({ place: placeOf(worker), online: worker.online, available: canUseWorker(worker.id), connection: workerSnapshots[worker.id]?.status }))}
            workerDiscovery={{ signedIn: !!companyStatus.signedIn, loading: discovery.loading, error: discovery.error, checked: discovery.checked, onRefresh: discovery.refresh }}
            activeProjectId={activeWorker ? placeOf({ id: activeWorker, label: '' }).id : activeProjectId}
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
            {!activePlace && !activeWorker && engine.error && <ErrorNotice error={engine.error} connectionFailed={engine.status === 'error'} recovering={recovering} onReconnect={() => void reconnect()} onDismiss={codex.clearError} />}
            <div className="flex min-h-0 min-w-0 flex-1">
              <main className={`${compact && rightPanelShown ? 'hidden' : 'flex'} min-h-0 min-w-0 flex-1 flex-col`} aria-labelledby="page-title">
                {connectorsPage ? (
                  <ConnectorsPage engineReady={engine.status === 'ready'} cwd={activeProject?.path || undefined} />
                ) : schedulesPage ? (
                  <SchedulesPage projects={projects} defaultCwd={activeProject?.path} />
                ) : jobsPage ? (
                  <JobsPage workers={workers} />
                ) : activePlace ? (
                  <ChatView
                    key={`${activePlace.id}:${chatEpoch}`}
                    title={activeSession?.title ?? activePlace.name}
                    subtitle={
                      policyNotice ||
                      (openWorker
                        ? `On worker ${openWorker.label} · ${openWorker.online ? 'online' : 'offline'}${
                            activeSessionId && chat.threads[activeSessionId]?.cwd ? ` · ${chat.threads[activeSessionId].cwd}` : ''
                          }`
                        : activeSession
                          ? undefined
                          : activePlace.path || undefined)
                    }
                    detail={
                      openWorker
                        ? "Runs on the worker, under your company's Drones policy"
                        : activeSession
                          ? `Session in project ${activePlace.name}`
                          : activePlace.prompt || undefined
                    }
                    notice={openWorker ? <WorkerConnection worker={openWorker} state={remoteState} sessionId={activeSessionId} cwd={activeSessionId ? chat.threads[activeSessionId]?.cwd : undefined} recovering={recovering} loading={discovery.loading} onRefresh={discovery.refresh} onReconnect={() => void reconnect()} /> : undefined}
                    messages={activeSession ? (messages[activeSession.id] ?? []) : []}
                    onSend={sendMessage}
                    onResolveConfirmation={resolveConfirmation}
                    commands={slashCommands}
                    draft={draft}
                    running={sessionRunning}
                    loading={!!(activeSessionId && chat.loading[activeSessionId])}
                    onStop={() => {
                      if (activeSessionId) void client.stop(activeSessionId).catch(client.report);
                    }}
                    connection={{
                      status: needsSignIn ? 'signed-out' : !remoteAvailable || recovering ? 'unavailable' : chat.status,
                      error: chat.error,
                      label: openWorker ? workerConnectionLabel(remoteAvailable ? chat.status : 'unavailable', openWorker.label) : connectionLabel(chat.status),
                      onReconnect: reconnect,
                      onDismiss: client.clearError,
                      recovering,
                    }}
                    controls={
                      <div className="flex min-w-0 flex-wrap items-center gap-1">
                      <ModelSelector
                        models={needsSignIn ? [] : chat.models}
                        source={openWorker ? `Worker: ${openWorker.label}` : 'Local engine'}
                        disabled={needsSignIn || !remoteAvailable || recovering || chat.status !== 'ready' || sessionRunning}
                        modelId={model.modelId}
                        effort={model.effort}
                        onModelChange={model.chooseModel}
                        onEffortChange={model.setEffort}
                      />
                      <ContextIndicator usage={activeSessionId ? chat.usage[activeSessionId] : undefined} />
                      </div>
                    }
                  />
                ) : activeWorker ? (
                  <div className="flex flex-1 flex-col items-center justify-center gap-3 p-6 text-center">
                    <h1 id="page-title" className="text-lg font-medium">Worker unavailable</h1>
                    <p className="max-w-sm text-sm text-muted-foreground">This worker is not in the current authorized list. Refresh discovery or select a local project or another worker.</p>
                    <button type="button" disabled={discovery.loading || !companyStatus.signedIn} onClick={discovery.refresh} className="rounded-md border px-3 py-2 text-sm disabled:opacity-50">Refresh workers</button>
                    <button type="button" onClick={() => { resetChatView(); setActiveWorker(null); setActiveSessionId(null); }} className="rounded-md border px-3 py-2 text-sm">Back to local workspace</button>
                  </div>
                ) : (
                  <NoProject onCreate={() => setNewProjectOpen(true)} />
                )}
              </main>
              {!compact && rightPanelShown && (
                <ResizeHandle width={rightWidth} onResize={setRightWidth} initial={rightInitial} edge="left" label="Resize side panel" />
              )}
              {!sidePage && rightPanelShown && (
                <RightPanel
                  width={rightWidth}
                  compact={compact}
                  preview={panels.previewOpen}
                  onClose={panels.closeRightPanel}
                  project={localProject}
                  runs={activeRuns}
                  threadId={activeSessionId}
                  running={sessionRunning}
                />
              )}
            </div>
            {!sidePage && localProject && panels.terminalOpen && !(compact && rightPanelShown) && <TerminalPanel runs={activeRuns} onClose={panels.closeTerminal} />}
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
            onClose={() => { setSkillDraft(null); setSkillRevision(n => n + 1); }}
          />
        )}
        <SearchDialog
          open={searchOpen}
          onOpenChange={setSearchOpen}
          projects={projects}
          workers={workers.map(worker => ({ place: placeOf(worker), online: worker.online }))}
          sessions={sessions}
          onSelectProject={selectProject}
          onSelectSession={selectSession}
        />
        <NotificationCenter open={notificationsOpen} onOpenChange={setNotificationsOpen} />
        <SettingsDialog
          open={settingsOpen}
          onOpenChange={open => { setSettingsOpen(open); if (!open) setSkillRevision(n => n + 1); }}
          theme={theme.mode}
          onSetTheme={theme.choose}
          engineVersion={engineVersion}
          onEngineChanged={() => void codex.restart().catch(codex.report)}
          projectPath={activeProject?.path || undefined}
          project={activeProject}
          onDraft={!activeWorker && activeProject && nav.page === 'home' && !sessionRunning ? text => {
            setDraft({ text, key: Date.now() });
            setSkillRevision(n => n + 1);
            setSettingsOpen(false);
          } : undefined}
        />
        <NewProjectDialog open={newProjectOpen} onOpenChange={setNewProjectOpen} onCreate={createProject} existingProjects={projects} />
        <ConfirmDeleteDialog target={pendingDelete} onCancel={() => setPendingDelete(null)} onConfirm={confirmDelete} />
      </SidebarProvider>
    </TooltipProvider>
  );
}
