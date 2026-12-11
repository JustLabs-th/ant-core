import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { Cpu, RefreshCw, Send, Server, Square, X } from 'lucide-react';
import { Confirmation } from '@/components/chat/confirmation';
import { Markdown } from '@/components/chat/markdown';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { ScrollArea } from '@/components/ui/scroll-area';
import { Textarea } from '@/components/ui/textarea';
import { WorkerJobs } from '@/components/workers/worker-jobs';
import { useCompany } from '@/lib/company';
import {
  answered,
  applyNotice,
  emptySession,
  failTurn,
  running,
  startTurn,
  type WorkerItem,
  type WorkerSessionView,
  type WorkerTurn,
} from '@/lib/worker-turns';
import {
  answerWorker,
  closeWorkerSession,
  interruptWorkerTurn,
  listWorkers,
  onWorkerNotice,
  openWorkerSession,
  sendWorkerTurn,
  type Worker,
  type WorkerSession,
} from '@/lib/workers';

function Status({ online }: { online: boolean }) {
  return <Badge variant={online ? 'secondary' : 'outline'}>{online ? 'Online' : 'Offline'}</Badge>;
}

function Alert({ children }: { children: ReactNode }) {
  return (
    <p role="alert" className="text-sm text-destructive">
      {children}
    </p>
  );
}

/** One item of a turn: the reply as Markdown, a command with its output, anything else as a line. */
function Item({ item }: { item: WorkerItem }) {
  if (item.type === 'agentMessage') return item.text ? <Markdown>{item.text}</Markdown> : null;
  if (item.type === 'commandExecution') {
    return (
      <div className="rounded-lg border bg-muted/40 p-3 text-xs">
        <code className="font-mono">{item.command || 'a command'}</code>
        {item.aggregatedOutput && <pre className="mt-2 max-h-52 overflow-auto whitespace-pre-wrap break-all">{item.aggregatedOutput}</pre>}
      </div>
    );
  }
  if (item.type === 'userMessage' || item.type === 'reasoning') return null;
  return <p className="text-xs text-muted-foreground">{item.type}{item.status ? ` · ${item.status}` : ''}</p>;
}

function Turn({ turn, onAnswer }: { turn: WorkerTurn; onAnswer: (id: string | number, approve: boolean, text?: string) => void }) {
  return (
    <li className="space-y-3">
      <p className="ml-auto w-fit max-w-[85%] rounded-xl bg-muted px-3 py-2 text-sm whitespace-pre-wrap">{turn.prompt}</p>
      {turn.items.map(item => (
        <Item key={item.id} item={item} />
      ))}
      {turn.questions.map(q => (
        <Confirmation
          key={String(q.id)}
          request={{ id: String(q.id), kind: q.kind, command: q.text, state: q.state, options: q.options }}
          onApprove={() => onAnswer(q.id, true)}
          onDeny={() => onAnswer(q.id, false)}
          onAnswer={text => onAnswer(q.id, !!text.trim(), text)}
        />
      ))}
      {(turn.status === 'starting' || turn.status === 'inProgress') && (
        <p className="text-xs text-muted-foreground" aria-live="polite">
          {turn.status === 'starting' ? 'Sending to the worker…' : 'The worker is working…'}
        </p>
      )}
      {turn.status === 'interrupted' && <p className="text-xs text-muted-foreground">Stopped.</p>}
      {turn.error && <Alert>{turn.error}</Alert>}
    </li>
  );
}

/** Drive an ant-worker through ant-queen: pick a worker, open a session, run turns. */
export function WorkersPage() {
  const company = useCompany();
  const signedIn = !!company.status.signedIn;
  const [workers, setWorkers] = useState<Worker[]>([]);
  const [listError, setListError] = useState('');
  const [busy, setBusy] = useState(false);
  const [cwd, setCwd] = useState('');
  const [open, setOpen] = useState<WorkerSession | null>(null);
  const [view, setView] = useState<WorkerSessionView>(emptySession);
  const [prompt, setPrompt] = useState('');
  const [error, setError] = useState('');

  const load = useCallback(async () => {
    if (!signedIn) return;
    setBusy(true);
    try {
      setWorkers(await listWorkers());
      setListError('');
    } catch (reason) {
      setListError(String(reason));
    } finally {
      setBusy(false);
    }
  }, [signedIn]);

  useEffect(() => void load(), [load]);

  const session = open?.session;
  useEffect(() => {
    if (!session) return;
    const stop = onWorkerNotice(notice => {
      if (notice.session === session) setView(current => applyNotice(current, notice));
    });
    return () => void stop.then(unlisten => unlisten());
  }, [session]);

  const start = async (worker: Worker) => {
    setBusy(true);
    setError('');
    try {
      const opened = await openWorkerSession(worker.id, cwd);
      setView(emptySession());
      setOpen(opened);
    } catch (reason) {
      setError(String(reason));
    } finally {
      setBusy(false);
    }
  };

  const close = async () => {
    if (open) await closeWorkerSession(open.session).catch(() => undefined);
    setOpen(null);
    setView(emptySession());
    void load();
  };

  const send = async () => {
    const text = prompt.trim();
    if (!open || !text) return;
    setPrompt('');
    setView(current => startTurn(current, text));
    try {
      await sendWorkerTurn(open.session, text);
    } catch (reason) {
      setView(current => failTurn(current, String(reason)));
    }
  };

  const stop = async () => {
    const turn = view.turns[view.turns.length - 1]?.id;
    if (open && turn) await interruptWorkerTurn(open.session, turn).catch(reason => setError(String(reason)));
  };

  const answer = async (id: string | number, approve: boolean, text?: string) => {
    if (!open) return;
    try {
      await answerWorker(open.session, id, approve ? 'accept' : 'decline', text);
      setView(current => answered(current, id, approve));
    } catch (reason) {
      setError(String(reason));
    }
  };

  const worker = open && workers.find(w => w.id === open.worker);
  const live = running(view);

  return (
    <ScrollArea className="flex-1">
      <div className="mx-auto w-full max-w-4xl space-y-6 p-6 lg:p-10">
        <header className="flex flex-wrap items-end justify-between gap-3">
          <div>
            <div className="mb-2 flex items-center gap-2 text-muted-foreground">
              <Server className="size-5" aria-hidden="true" />
              <span className="text-xs">REMOTE</span>
            </div>
            <h1 id="page-title" className="text-2xl font-semibold tracking-tight">
              {open ? (worker?.label ?? open.worker) : 'Workers'}
            </h1>
            {open && (
              <p className="mt-1 text-sm text-muted-foreground">
                {open.worker}
                {open.thread.cwd ? ` · ${open.thread.cwd}` : ''}
              </p>
            )}
          </div>
          {open ? (
            <Button variant="outline" size="sm" onClick={() => void close()}>
              <X aria-hidden="true" />
              Close session
            </Button>
          ) : (
            <Button variant="outline" size="sm" disabled={!signedIn || busy} onClick={() => void load()}>
              <RefreshCw aria-hidden="true" />
              Reload
            </Button>
          )}
        </header>

        {error && <Alert>{error}</Alert>}

        {!signedIn ? (
          <p className="text-sm text-muted-foreground">Sign in with your company account to drive a worker.</p>
        ) : !open ? (
          <>
            <label className="block space-y-1.5 text-sm">
              <span className="font-medium">Folder on the worker</span>
              <Input value={cwd} onChange={event => setCwd(event.target.value)} placeholder="The worker's own folder" className="max-w-md" />
            </label>
            {listError && <Alert>{listError}</Alert>}
            {!listError && workers.length === 0 && !busy && (
              <p className="text-sm text-muted-foreground">The company has not given your account any workers to drive yet.</p>
            )}
            <ul className="grid gap-3 md:grid-cols-2">
              {workers.map(w => (
                <li key={w.id} className="flex items-center gap-4 rounded-xl border p-4">
                  <div className="flex size-12 shrink-0 items-center justify-center rounded-lg border bg-muted/40 text-muted-foreground">
                    <Cpu className="size-6" aria-hidden="true" />
                  </div>
                  <div className="min-w-0 flex-1">
                    <h3 className="truncate text-sm font-semibold">{w.label}</h3>
                    <p className="mt-0.5 truncate text-xs text-muted-foreground">{w.id}</p>
                  </div>
                  <Status online={w.online} />
                  <Button size="sm" disabled={!w.online || busy} onClick={() => void start(w)}>
                    Start session
                  </Button>
                </li>
              ))}
            </ul>
            <WorkerJobs workers={workers} />
          </>
        ) : (
          <>
            {view.offline && !view.ended && (
              <p className="text-sm text-muted-foreground">The worker lost its connection; the session waits for it to come back.</p>
            )}
            {view.notice && <Alert>{view.notice}</Alert>}
            <ol className="space-y-6">
              {view.turns.map((turn, i) => (
                <Turn key={i} turn={turn} onAnswer={(id, approve, text) => void answer(id, approve, text)} />
              ))}
            </ol>
            {view.ended ? (
              <p className="text-sm text-muted-foreground">This session ended: {view.ended}</p>
            ) : (
              <form
                className="flex items-end gap-2"
                onSubmit={event => {
                  event.preventDefault();
                  void send();
                }}
              >
                <Textarea
                  value={prompt}
                  onChange={event => setPrompt(event.target.value)}
                  onKeyDown={event => {
                    if (event.key === 'Enter' && !event.shiftKey) {
                      event.preventDefault();
                      void send();
                    }
                  }}
                  placeholder="What should the worker do?"
                  aria-label="Message to the worker"
                  disabled={live}
                />
                {live ? (
                  <Button type="button" variant="outline" onClick={() => void stop()}>
                    <Square aria-hidden="true" />
                    Stop
                  </Button>
                ) : (
                  <Button type="submit" disabled={!prompt.trim()}>
                    <Send aria-hidden="true" />
                    Send
                  </Button>
                )}
              </form>
            )}
          </>
        )}
      </div>
    </ScrollArea>
  );
}
