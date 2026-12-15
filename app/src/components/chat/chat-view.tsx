import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { copyText } from '@/lib/clipboard';
import { ArrowDownIcon, CheckIcon, ChevronRightIcon, CopyIcon, FileIcon } from 'lucide-react';
import { ChainOfThought, type ChainStep } from '@/components/chat/chain-of-thought';
import { type ConfirmationRequest } from '@/components/chat/confirmation';
import { ConfirmationQueue } from '@/components/chat/confirmation-queue';
import { Confirmation } from '@/components/chat/confirmation';
import { Plan, type PlanData } from '@/components/chat/plan';
import { Markdown } from '@/components/chat/markdown';
import { PromptInput } from '@/components/chat/prompt-input';
import { type ReasoningData } from '@/components/chat/reasoning';
import { type SandboxRunData } from '@/components/chat/sandbox-run';
import { Sources, type Source } from '@/components/chat/sources';
import { StackTrace } from '@/components/chat/stack-trace';
import { ActivityLine, TurnSummary, words } from '@/components/chat/turn-activity';
import { LiveLine, WorkGroup, type Segment } from '@/components/chat/work-log';
import type { TokenBreakdown, Decision, SlashCommand } from '@/lib/codex';
import { ScrollArea } from '@/components/ui/scroll-area';
import { isNearChatEnd } from '@/lib/chat-input';
import { recentStart, earlierStart, HISTORY_BATCH, lastMatching } from '@/lib/render-performance';
import { activityCounts, activitySummary } from '@/lib/activity-state';
import { collectReviewFiles } from '@/lib/code-review';
import { ErrorNotice } from '@/components/layout/error-notice';
import { ReviewButton } from '@/components/panels/code-review';

export interface Message {
  /** The turn in order: text, and the steps taken between pieces of text. */
  segments?: Segment[];
  /** While the turn runs: what the agent is doing right now. */
  live?: string;
  id: string;
  role: 'user' | 'assistant';
  text: string;
  files: string[];
  /** Images attached to a user message, as data URLs. */
  images?: string[];
  /** Work an assistant message did before answering. */
  reasoning?: ReasoningData;
  plan?: PlanData;
  steps?: ChainStep[];
  /** Commands and file changes of this turn. They are listed under Background tasks, not in the chat. */
  runs?: SandboxRunData[];
  /** The turn is still going. With a plan, the chat shows only the plan until the answer is final. */
  running?: boolean;
  /** Full stack traces of errors the assistant hit. */
  errors?: string[];
  /** Pages the assistant read, listed after the reply. */
  sources?: Source[];
  /** Commands the assistant asked permission to run. */
  confirmations?: ConfirmationRequest[];
  /** Where the turn's changes were saved (the company Git server), once that has happened. */
  publish?: { status: 'saved' | 'open' | 'skipped' | 'error'; message: string; url?: string };
  /** While the turn runs: what the agent is doing now, when the turn started (ms since 1970). */
  activity?: string;
  startedMs?: number;
  /** After it ends: how it ended and how long it took (ms). */
  outcome?: 'completed' | 'failed' | 'interrupted';
  elapsedMs?: number;
  /** Tokens the turn has used (growing while it runs). Absent when the engine reported none. */
  tokens?: TokenBreakdown;
}

interface ChatViewProps {
  /** Shown above the input, e.g. the project's settings to approve. */
  notice?: ReactNode;
  /** What typing `/` in the box offers. */
  commands?: SlashCommand[];
  title: string;
  subtitle?: string;
  detail?: string;
  messages: Message[];
  onSend: (text: string, files: File[]) => void | boolean | Promise<boolean | void>;
  controls?: ReactNode;
  onResolveConfirmation: (messageId: string, confirmationId: string, decision: Decision, answer?: string) => void | Promise<void>;
  /** Text to put back in the box. */
  draft?: { text: string; key: number } | null;
  connection?: { status: string; error: string; label: string; onReconnect: () => void; onDismiss: () => void; recovering?: boolean };
  running?: boolean;
  loading?: boolean;
  onStop?: () => void;
}


function CopyMessageButton({ text }: { text: string }) {
  const [copied, setCopied] = useState(false);

  async function copy() {
    if (await copyText(text)) {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    }
  }

  return (
    <button
      type="button"
      aria-label={copied ? 'Copied' : 'Copy message'}
      title="Copy message"
      onClick={() => void copy()}
      className="w-fit rounded-md p-1 text-muted-foreground opacity-0 transition-opacity group-hover/message:opacity-100 hover:bg-muted hover:text-foreground focus-visible:opacity-100"
    >
      {copied ? (
        <CheckIcon className="size-3.5" aria-hidden="true" />
      ) : (
        <CopyIcon className="size-3.5" aria-hidden="true" />
      )}
    </button>
  );
}

/**
 * An answer without the clutter: thoughts are left out (they stream in the side panel). While the turn
 * runs, its text and steps show as they happen; once it is done, everything before the final reply
 * folds into one "Worked for …" line.
 */
function TurnBody({ segments, running, elapsedMs }: { segments: Segment[]; running: boolean; elapsedMs?: number }) {
  const [override, setOverride] = useState<boolean | null>(null);
  const shown = segments.filter(s => s.kind !== 'thinking');
  const render = (s: Segment) =>
    s.kind === 'text' ? <Markdown key={s.id}>{s.text}</Markdown> : s.kind === 'work' ? <WorkGroup key={s.id} steps={s.steps} /> : null;
  if (running) return <>{shown.map(render)}</>;
  const lastText = shown.map(s => s.kind).lastIndexOf('text');
  const final = lastText >= 0 ? shown.slice(lastText) : [];
  const before = lastText >= 0 ? shown.slice(0, lastText) : shown;
  const counts = activityCounts(before.flatMap(segment => segment.kind === 'work' ? segment.steps : []));
  const open = override ?? (counts.failed > 0 || counts.stopped > 0 || lastText < 0);
  return (
    <>
      {before.length > 0 && (
        <div className="flex min-w-0 flex-col gap-2 text-sm text-muted-foreground">
          <button
            type="button"
            onClick={() => setOverride(!open)}
            aria-expanded={open}
            className="flex w-fit items-center gap-1 py-0.5 hover:text-foreground"
          >
            {elapsedMs !== undefined ? `Worked for ${words(elapsedMs)}` : 'Worked'}
            {counts.total > 0 && <span className={counts.failed ? 'text-xs text-destructive' : 'text-xs'}>· {activitySummary(counts)}</span>}
            <ChevronRightIcon className={`size-3.5 transition-transform ${open ? 'rotate-90' : ''}`} aria-hidden="true" />
          </button>
          {open && <div className="ml-1 flex flex-col gap-2 border-l pl-3">{before.map(render)}</div>}
        </div>
      )}
      {final.map(render)}
    </>
  );
}

/** Stable projected messages avoid re-rendering historical Markdown on every streamed delta. */
const MessageRow = memo(function MessageRow({message}: {message: Message}) {
  return (
              <div className={message.role === 'user' ? 'flex justify-end' : 'flex justify-start'}>
                <div
                  className={`group/message flex min-w-0 flex-col gap-1 ${message.role === 'user' ? 'max-w-[90%] items-end sm:max-w-[80%]' : 'w-full items-start'}`}
                >
                  <div
                    className={`text-sm leading-relaxed ${message.role === 'user' ? 'min-w-0 max-w-full break-words rounded-2xl bg-muted px-4 py-2.5' : 'flex w-full min-w-0 flex-col gap-3 px-1'}`}
                  >
                    {message.role === 'assistant' && message.segments ? (
                      <>
                        {message.plan && <Plan plan={message.plan} />}
                        <TurnBody segments={message.segments} running={!!message.running} elapsedMs={message.elapsedMs} />
                        {message.running && (
                          <LiveLine
                            text={message.live || message.activity || 'Working'}
                            startedMs={message.startedMs}
                            tokens={message.tokens}
                            detail={message.segments.flatMap(s => (s.kind === 'thinking' && s.running ? [s.text] : []))[0]}
                          />
                        )}
                        {message.errors?.map((stack, index) => <StackTrace key={index} stack={stack} defaultOpen />)}
                        {!message.running && message.outcome && (
                          <TurnSummary outcome={message.outcome} elapsedMs={message.elapsedMs} tokens={message.tokens} />
                        )}
                      </>
                    ) : (
                    <>
                    {/* While it works, what the agent is doing sits above the plan, so it is seen first. */}
                    {message.role === 'assistant' && message.running && message.activity && (
                      <ActivityLine
                        activity={message.activity}
                        label={message.plan?.steps.find(step => step.status === 'running')?.title}
                        startedMs={message.startedMs}
                        tokens={message.tokens}
                      />
                    )}
                    {message.plan && <Plan plan={message.plan} />}
                    {message.steps && message.steps.length > 0 && <ChainOfThought steps={message.steps} />}
                    {message.errors?.map((stack, index) => (
                      <StackTrace key={index} stack={stack} defaultOpen />
                    ))}
                    {message.images && message.images.length > 0 && (
                      <div className="mb-2 flex flex-wrap gap-1.5">
                        {message.images.map((url, index) => (
                          <a key={index} href={url} target="_blank" rel="noreferrer" aria-label={`Image ${index + 1}`}>
                            <img src={url} alt="" loading="lazy" decoding="async" className="max-h-48 max-w-full rounded-lg border object-contain sm:max-w-64" />
                          </a>
                        ))}
                      </div>
                    )}
                    {message.files.length > 0 && (
                      <div className="mb-2 flex flex-wrap gap-1.5">
                        {message.files.map((name, index) => (
                          <span
                            key={`${name}-${index}`}
                            className="flex items-center gap-1.5 rounded-lg border bg-background px-2 py-1 text-xs"
                          >
                            <FileIcon className="size-3.5" aria-hidden="true" />
                            {name}
                          </span>
                        ))}
                      </div>
                    )}
                    {message.role === 'assistant' ? (
                      !(message.running && message.plan) && <Markdown>{message.text}</Markdown>
                    ) : (
                      <p className="whitespace-pre-wrap">{message.text}</p>
                    )}
                    {message.publish && (
                      <p
                        className={`text-xs ${message.publish.status === 'error' ? 'text-destructive' : 'text-muted-foreground'}`}
                      >
                        {message.publish.message}
                      </p>
                    )}
                    {message.sources && !message.running && <Sources sources={message.sources} />}
                    {message.role === 'assistant' && !message.running && message.outcome && (
                      <TurnSummary outcome={message.outcome} elapsedMs={message.elapsedMs} tokens={message.tokens} />
                    )}
                    </>
                    )}
                  </div>
                  {message.confirmations?.some(request => request.state !== 'requested') && (
                    <details className="w-full rounded-md border px-2 py-1 text-xs text-muted-foreground">
                      <summary className="cursor-pointer">Approval history · {message.confirmations.filter(request => request.state !== 'requested').length}</summary>
                      <div className="mt-2 flex flex-col gap-1 break-all">{message.confirmations.filter(request => request.state !== 'requested').map(request => <Confirmation key={request.id} request={request} onApprove={() => undefined} onDeny={() => undefined} />)}</div>
                    </details>
                  )}
                  <div className="flex items-center gap-0.5">
                    {message.text && !message.running && <CopyMessageButton text={message.text} />}
                    {message.role === 'assistant' && message.runs && <ReviewButton files={collectReviewFiles(message.runs)} compact />}
                  </div>
                </div>
              </div>
  );
});

export function ChatView({
  title,
  subtitle,
  detail,
  messages,
  onSend,
  controls,
  onResolveConfirmation,
  commands,
  notice,
  draft,
  connection,
  running = false,
  loading = false,
  onStop,
}: ChatViewProps) {
  const scrollRef = useRef<HTMLDivElement>(null);
  const contentRef = useRef<HTMLDivElement>(null);
  const [atEnd, setAtEnd] = useState(true);
  const pendingConfirmations = useMemo(() => messages.flatMap(message =>
    (message.confirmations || [])
      .filter(request => request.state === 'requested')
      .map(request => ({ messageId: message.id, request })),
  ), [messages]);
  /** Follow new output while the reader is at the bottom; stop once they scroll up to read. */
  const following = useRef(true);
  const lastUserId = lastMatching(messages, message => message.role === 'user')?.id;
  const latestStart = recentStart(messages.length);
  const [historyStart, setHistoryStart] = useState<number | null>(null);
  const historyStartIndex = Math.min(historyStart ?? latestStart, latestStart);
  const visibleMessages = useMemo(() => messages.slice(historyStartIndex), [messages, historyStartIndex]);
  const restoreAnchor = useRef<{height:number;top:number} | null>(null);
  function showEarlier() {
    const box = scrollRef.current;
    if (box) restoreAnchor.current = {height:box.scrollHeight,top:box.scrollTop};
    following.current = false;
    setHistoryStart(earlierStart(historyStartIndex));
  }
  function showRecent() {
    restoreAnchor.current = null;
    following.current = true;
    setHistoryStart(latestStart);
    jumpToEnd();
  }
  const previousUserId = useRef(lastUserId);
  function jumpToEnd() {
    following.current = true;
    const box = scrollRef.current;
    if (box) box.scrollTop = box.scrollHeight;
    setAtEnd(true);
  }
  useLayoutEffect(() => {
    if (historyStart === null && messages.length) setHistoryStart(latestStart);
    const anchor = restoreAnchor.current;
    const box = scrollRef.current;
    if (anchor && box) {
      restoreAnchor.current = null;
      box.scrollTop = anchor.top + Math.max(0, box.scrollHeight - anchor.height);
      setAtEnd(isNearChatEnd(box.scrollHeight, box.scrollTop, box.clientHeight));
      return;
    }
    // Follow the user's own new message, not new assistant messages while reading history.
    if (lastUserId !== previousUserId.current && lastUserId) following.current = true;
    previousUserId.current = lastUserId;
    if (following.current) jumpToEnd();
  }, [messages, running, lastUserId, historyStart, latestStart]);
  useEffect(() => {
    const box = scrollRef.current;
    const content = contentRef.current;
    if (!box || !content || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => {
      if (following.current) jumpToEnd();
      else setAtEnd(isNearChatEnd(box.scrollHeight, box.scrollTop, box.clientHeight));
    });
    observer.observe(box);
    observer.observe(content);
    return () => observer.disconnect();
  }, []);

  return (
    <div className="relative flex min-h-0 flex-1 flex-col">
      {connection?.error && <ErrorNotice error={connection.error} connectionFailed={connection.status === 'error'} recovering={connection.recovering} onReconnect={connection.onReconnect} onDismiss={connection.onDismiss} />}
      <ScrollArea
        className="flex-1"
        viewportRef={scrollRef}
        viewportProps={{
          className: 'min-h-0',
          onScroll: event => {
            const box = event.currentTarget;
            const near = isNearChatEnd(box.scrollHeight, box.scrollTop, box.clientHeight);
            following.current = near;
            setAtEnd(near);
          },
        }}
      >
        <div ref={contentRef} className="min-h-full">
        {messages.length === 0 ? (
          <div className="flex h-full items-center justify-center p-8">
            <div className="w-full max-w-md text-center">
              <p className="mb-4 text-[10px] tracking-[.25em] text-muted-foreground">ANT CODE</p>
              <h1 id="page-title" className="text-2xl font-medium tracking-tight">
                {title}
              </h1>
              {subtitle && (
                <p className="mt-2 truncate text-xs text-muted-foreground" title={subtitle}>
                  {subtitle}
                </p>
              )}
              {detail && <p className="mt-3 text-sm leading-relaxed text-muted-foreground">{detail}</p>}
              {loading && <p role="status" className="mt-4 text-xs text-muted-foreground">Loading session…</p>}
              {!loading && running && <p role="status" className="mt-4 text-xs text-muted-foreground">Starting…</p>}
            </div>
          </div>
        ) : (
          <div className="mx-auto flex w-full max-w-3xl flex-col gap-4 px-3 py-5 sm:px-6">
            <h1 id="page-title" className="sr-only">
              {title}
            </h1>
            {historyStartIndex > 0 && <div className="flex flex-col items-center gap-1 py-2 text-xs text-muted-foreground">
              <span>{historyStartIndex} earlier messages not currently displayed</span>
              <button type="button" onClick={showEarlier} className="rounded-md border px-3 py-1.5 hover:bg-muted">Load {Math.min(HISTORY_BATCH, historyStartIndex)} earlier messages</button>
            </div>}
            {historyStartIndex < latestStart && <button type="button" onClick={showRecent} className="self-center rounded border px-2 py-1 text-xs text-muted-foreground hover:bg-muted">Show recent messages only</button>}
            {visibleMessages.map(message => <MessageRow key={message.id} message={message} />)}
            {loading && (
              <p role="status" className="text-xs text-muted-foreground">
                Loading session…
              </p>
            )}
            {/* The turn has started but nothing of it is on screen yet. */}
            {!loading && running && messages[messages.length - 1]?.role !== 'assistant' && (
              <ActivityLine activity="Starting" />
            )}
          </div>
        )}
        </div>
      </ScrollArea>
      <div className="relative z-10 shrink-0 border-t bg-background">
        {!atEnd && <button type="button" onClick={jumpToEnd} className="absolute bottom-full left-1/2 mb-2 flex -translate-x-1/2 items-center gap-1 rounded-full border bg-background px-3 py-1.5 text-xs shadow-sm hover:bg-muted" aria-label="Jump to latest message"><ArrowDownIcon className="size-3.5" aria-hidden="true" /> Latest message</button>}
        <div className="mx-auto w-full max-w-3xl px-3 pt-3 pb-2 sm:px-6">
          <div className="max-h-[32svh] overflow-y-auto">
          {notice}
          <ConfirmationQueue items={pendingConfirmations} onResolve={onResolveConfirmation} disabled={!!connection && connection.status !== 'ready'} />
          </div>
          <PromptInput
            onSend={onSend}
            placeholder="Message ant..."
            controls={controls}
            draft={draft}
            disabled={connection ? connection.status !== 'ready' || loading : false}
            running={running}
            onStop={onStop}
            commands={commands}
          />
          <p
            className="mt-2 flex items-center justify-center gap-2 text-center text-xs text-muted-foreground"
            data-testid="codex-status"
          >
            {connection?.label || 'UI preview'}
            {connection?.status === 'error' && (
              <button type="button" disabled={connection.recovering} onClick={connection.onReconnect} className="underline disabled:opacity-50">
                Reconnect
              </button>
            )}
          </p>
        </div>
      </div>
    </div>
  );
}
