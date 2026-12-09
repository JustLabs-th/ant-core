import { useState, type ReactNode } from 'react';
import { ChainOfThought } from '@/components/chat/chain-of-thought';
import { Confirmation, type ConfirmationRequest } from '@/components/chat/confirmation';
import { ConfirmationQueue, type QueuedConfirmation } from '@/components/chat/confirmation-queue';
import { ModelSelector } from '@/components/chat/model-selector';
import { NewProjectDialog } from '@/components/dialogs/new-project-dialog';
import { Plan } from '@/components/chat/plan';
import { Markdown } from '@/components/chat/markdown';
import { PromptInput } from '@/components/chat/prompt-input';
import { Reasoning } from '@/components/chat/reasoning';
import { SandboxRun } from '@/components/chat/sandbox-run';
import { SaveSkillDialog } from '@/components/dialogs/save-skill-dialog';
import { SettingsDialog } from '@/components/dialogs/settings-dialog';
import { useTheme } from '@/hooks/use-theme';
import { Sources } from '@/components/chat/sources';
import { StackTrace } from '@/components/chat/stack-trace';
import { ActivityLine, TurnSummary } from '@/components/chat/turn-activity';
import { ContextView } from '@/components/panels/session-overview';
import { RightPanel } from '@/components/panels/right-panel';
import { TerminalPanel } from '@/components/panels/terminal-panel';
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog';
import { Button } from '@/components/ui/button';
import { ScrollArea } from '@/components/ui/scroll-area';
import { TooltipProvider } from '@/components/ui/tooltip';
import { models, type Effort } from '@/lib/models';
import { buildSkillDraft } from '@/lib/skills';
import { sampleCharts, sampleReply } from '@/lib/sample-markdown';

function Group({ title, note, children }: { title: string; note?: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-3 border-b py-8 last:border-b-0">
      <div>
        <h2 className="text-base font-semibold">{title}</h2>
        {note && <p className="mt-0.5 text-sm text-muted-foreground">{note}</p>}
      </div>
      <div className="flex flex-col gap-4">{children}</div>
    </section>
  );
}

function State({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-col gap-1.5">
      <p className="text-[11px] font-medium tracking-wide text-muted-foreground uppercase">{label}</p>
      {children}
    </div>
  );
}

const stackSample = [
  "Error: ENOENT: no such file or directory, open 'bench/results.csv'",
  'at readResults (src/bench/read.ts:14:22)',
  'at runBenchmark (src/bench/run.ts:31:9)',
  'at Object.openSync (node:fs:573:18)',
  'at Module._compile (node_modules/ts-node/dist/index.js:1621:23)',
].join('\n');

function QueueDemo() {
  const make = (id: string, command: string): QueuedConfirmation => ({
    messageId: 'm',
    request: { id, command, state: 'requested', cwd: 'E:/Projects/test/work-logs' },
  });
  const [items, setItems] = useState<QueuedConfirmation[]>([
    make('a', 'powershell.exe -Command "Get-ChildItem -Force E:/Projects/test/work-logs | Select-Object Name, Length"'),
    make('b', 'powershell.exe -Command "Get-Content C:/Users/me/.liam/skills/liam-nextjs-project/SKILL.md"'),
    make('c', 'powershell.exe -Command "Test-Path E:/Projects/test/work-logs/node_modules"'),
  ]);
  return items.length ? (
    <ConfirmationQueue
      items={items}
      onResolve={(_, id) => setItems(current => current.filter(item => item.request.id !== id))}
    />
  ) : (
    <Button
      variant="outline"
      size="sm"
      className="w-fit"
      onClick={() => setItems([make('a', 'pnpm ui:check'), make('b', 'git status'), make('c', 'ls')])}
    >
      Reset
    </Button>
  );
}

export function Gallery() {
  const [modelId, setModelId] = useState(models[0].id);
  const [effort, setEffort] = useState<Effort>(models[0].defaultEffort);
  const theme = useTheme();
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [projectOpen, setProjectOpen] = useState(false);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [skillOpen, setSkillOpen] = useState(false);
  const [preview, setPreview] = useState(false);
  const [request, setRequest] = useState<ConfirmationRequest>({
    id: 'a',
    command: 'pnpm ui:build',
    state: 'requested',
  });


  return (
    <TooltipProvider>
      <div className="h-svh overflow-y-auto">
        <div className="mx-auto max-w-3xl px-6 pb-24">
          <header className="flex items-center justify-between py-6">
            <div>
              <p className="text-[10px] tracking-[.25em] text-muted-foreground">ANT CODE</p>
              <h1 className="text-2xl font-medium tracking-tight">Component gallery</h1>
              <p className="mt-1 text-sm text-muted-foreground">
                Every component in the app, in every state (all data is sample data)
              </p>
            </div>
            <Button variant="outline" size="sm" onClick={() => theme.choose(theme.mode === 'dark' ? 'light' : 'dark')}>
              {theme.mode === 'dark' ? 'Light' : 'Dark'}
            </Button>
          </header>

          <Group title="Prompt input + Model selector" note="Enter sends, Shift+Enter adds a line, + attaches files">
            <PromptInput
              onSend={() => undefined}
              placeholder="Message ant..."
              controls={
                <ModelSelector
                  modelId={modelId}
                  effort={effort}
                  onModelChange={next => {
                    setModelId(next.id);
                    if (!next.efforts.includes(effort)) setEffort(next.defaultEffort);
                  }}
                  onEffortChange={setEffort}
                />
              }
            />
          </Group>

          <Group title="Markdown reply" note="Headings, bold, tables, lists, code blocks (with a copy button) and charts">
            <Markdown>{sampleReply}</Markdown>
          </Group>

          <Group title="Charts" note="```chart blocks in JSON: bar, line, area, pie">
            <Markdown>{sampleCharts}</Markdown>
          </Group>

          <Group title="Reasoning" note="Thinking opens while the model thinks; when done it shows Thought with the time taken">
            <State label="Thinking (running)">
              <Reasoning reasoning={{ running: true, text: 'Comparing the two harnesses on start-up time first…' }} />
            </State>
            <State label="Thinking, no text yet">
              <Reasoning reasoning={{ running: true, text: '' }} />
            </State>
            <State label="Thought (done, 12s)">
              <Reasoning
                reasoning={{ seconds: 12, text: 'List the candidates, run one benchmark on each, then summarise.' }}
              />
            </State>
          </Group>

          <Group title="Plan" note="The header shows progress; each step is done / in progress / pending">
            <State label="In progress">
              <Plan
                plan={{
                  title: 'compare harness speed',
                  steps: [
                    { id: '1', title: 'Collect the harness candidates', status: 'done' },
                    { id: '2', title: 'Run the same benchmark on each', status: 'running' },
                    { id: '3', title: 'Summarise the results', status: 'pending' },
                  ],
                }}
              />
            </State>
            <State label="All done">
              <Plan
                plan={{
                  title: 'fix the build',
                  steps: [
                    { id: '1', title: 'Reproduce the failure', status: 'done' },
                    { id: '2', title: 'Patch the import', status: 'done' },
                  ],
                }}
              />
            </State>
          </Group>

          <Group title="Chain of thought" note="A summary of the work; expand each step to see its findings and output">
            <State label="Running (open while working)">
              <ChainOfThought
                steps={[
                  { id: '1', title: 'Read codex-rs/README.md' },
                  { id: '2', title: 'Searching for models.json', status: 'running' },
                ]}
              />
            </State>
            <State label="Done">
              <ChainOfThought
                steps={[
                  { id: '1', title: 'Read codex-rs/README.md' },
                  { id: '2', title: 'Searched the code for models.json', tags: ['models-manager', 'models.json'] },
                  { id: '3', title: 'Ran pnpm ui:check', output: '> tsc --noEmit\n\nNo errors.' },
                ]}
              />
            </State>
            <State label="With a failed step">
              <ChainOfThought
                steps={[
                  { id: '1', title: 'Read bench/run.py' },
                  {
                    id: '2',
                    title: 'Failed to read bench/results.csv',
                    status: 'error',
                    output: "ENOENT: no such file or directory, open 'bench/results.csv'",
                  },
                ]}
              />
            </State>
          </Group>

          <Group title="Working status, turn summary, Context" note="Status line with time and tokens while the agent works, the summary when it ends, and the Context box in the side panel">
            <State label="Working (live timer)">
              <ActivityLine
                activity="Running a command"
                label="Switching the new status and panel texts to English"
                startedMs={Date.now() - 17_000}
                tokens={{ total: 18_300, input: 16_900, cached: 9_000, output: 1_400, reasoning: 0 }}
              />
            </State>
            <State label="Working, waiting for approval, no token report">
              <ActivityLine activity="Waiting for your approval" startedMs={Date.now() - 9_000} />
            </State>
            <State label="Finished">
              <TurnSummary outcome="completed" elapsedMs={192_000} tokens={{ total: 54_200, input: 49_800, cached: 30_000, output: 4_400, reasoning: 0 }} />
            </State>
            <State label="Stopped by the person">
              <TurnSummary outcome="interrupted" elapsedMs={41_000} tokens={{ total: 7_300, input: 6_900, cached: 0, output: 400, reasoning: 0 }} />
            </State>
            <State label="Failed, no token report">
              <TurnSummary outcome="failed" elapsedMs={12_000} />
            </State>
            <State label="Context box (right panel)">
              <div className="w-80 rounded-lg border">
                <ContextView
                  running={false}
                  compacting={false}
                  onCompact={() => undefined}
                  usage={{
                    window: 65_536,
                    total: { total: 54_200, input: 49_800, cached: 30_000, output: 4_400, reasoning: 0 },
                    last: { total: 26_800, input: 25_100, cached: 11_900, output: 1_700, reasoning: 0 },
                  }}
                />
              </div>
            </State>
            <State label="Context box, nothing reported yet">
              <div className="w-80 rounded-lg border">
                <ContextView running={false} compacting={false} onCompact={() => undefined} />
              </div>
            </State>
          </Group>

          <Group title="Confirmation queue" note="Waiting requests stack above the input, one at a time; answering one shows the next">
            <State label="3 waiting (interactive)">
              <QueueDemo />
            </State>
            <State label="1 waiting">
              <ConfirmationQueue
                items={[
                  {
                    messageId: 'm',
                    request: { id: 'only', command: 'pnpm ui:check', state: 'requested', cwd: 'E:/Projects/test' },
                  },
                ]}
                onResolve={() => undefined}
              />
            </State>
          </Group>

          <Group title="Confirmation" note="Asks to run a command and shrinks to one line once answered (try it)">
            <State label="Requested (interactive)">
              <Confirmation
                request={request}
                onApprove={() => setRequest(current => ({ ...current, state: 'approved' }))}
                onDeny={() => setRequest(current => ({ ...current, state: 'denied' }))}
              />
              {request.state !== 'requested' && (
                <Button
                  variant="outline"
                  size="sm"
                  className="w-fit"
                  onClick={() => setRequest(current => ({ ...current, state: 'requested' }))}
                >
                  Reset
                </Button>
              )}
            </State>
            <State label="Approved">
              <Confirmation
                request={{ id: 'b', command: 'pnpm ui:check', state: 'approved' }}
                onApprove={() => undefined}
                onDeny={() => undefined}
              />
            </State>
            <State label="Denied">
              <Confirmation
                request={{ id: 'c', command: 'rm -rf dist', state: 'denied' }}
                onApprove={() => undefined}
                onDeny={() => undefined}
              />
            </State>
          </Group>

          <Group title="Sandbox run" note="A command that ran, with Code / Console tabs">
            <State label="Completed">
              <SandboxRun
                run={{
                  id: '1',
                  title: 'Ran pnpm ui:check',
                  state: 'completed',
                  code: 'pnpm ui:check',
                  output: '> tsc --noEmit\n\nNo errors.',
                }}
              />
            </State>
            <State label="Running">
              <SandboxRun
                run={{
                  id: '2',
                  title: 'Running pnpm ui:build',
                  state: 'running',
                  code: 'pnpm ui:build',
                  output: 'vite v8.3.5 building for production...',
                }}
              />
            </State>
            <State label="Error">
              <SandboxRun
                run={{
                  id: '3',
                  title: 'Ran python bench/run.py',
                  state: 'error',
                  code: 'python bench/run.py',
                  output: 'FileNotFoundError: bench/results.csv',
                }}
              />
            </State>
          </Group>

          <Group title="Stack trace" note="Library frames are dimmed; has a copy button">
            <StackTrace stack={stackSample} defaultOpen />
          </Group>

          <Group title="Sources" note="Counts unique URLs only">
            <Sources
              sources={[
                { url: 'https://github.com/openai/codex', title: 'openai/codex on GitHub' },
                { url: 'https://tauri.app/start/' },
                { url: 'https://ui.shadcn.com/docs/components' },
              ]}
            />
          </Group>

          <Group title="Right panel" note="Overview; Preview takes its place when open">
            <div className="flex h-[28rem] justify-end overflow-hidden rounded-lg border">
              <RightPanel
                preview={preview}
                onClose={() => setPreview(false)}
                project={{ id: 'p', name: 'harness', prompt: '', path: 'E:\\Projects\\harness' }}
                runs={[
                  { id: '1', title: 'Running pnpm ui:build', state: 'running' },
                  { id: '2', title: 'Ran pnpm ui:check', state: 'completed' },
                  { id: '3', title: 'Ran python bench/run.py', state: 'error' },
                ]}
              />
            </div>
          </Group>

          <Group title="Scroll area" note="The scrollbar stays hidden until you scroll or point at it">
            <ScrollArea className="h-48 rounded-lg border" viewportProps={{ className: 'p-3 text-sm' }}>
              {Array.from({ length: 40 }, (_, index) => (
                <p key={index}>Line {index + 1}</p>
              ))}
            </ScrollArea>
          </Group>

          <Group title="Terminal panel">
            <div className="overflow-hidden rounded-lg border">
              <TerminalPanel onClose={() => undefined} />
            </div>
          </Group>

          <Group title="Dialogs" note="Click to open">
            <div className="flex flex-wrap gap-2">
              <Button variant="outline" onClick={() => setProjectOpen(true)}>
                New project
              </Button>
              <Button variant="outline" onClick={() => setSettingsOpen(true)}>
                Settings
              </Button>
              <Button variant="outline" onClick={() => setDeleteOpen(true)}>
                Delete confirmation
              </Button>
              <Button variant="outline" onClick={() => setSkillOpen(true)}>
                Save as skill
              </Button>
            </div>
          </Group>
        </div>

        {skillOpen && (
          <SaveSkillDialog
            draft={buildSkillDraft('Weekly harness report', [
              { id: '1', role: 'user', text: 'Summarize the benchmark results for every harness', files: [] },
              {
                id: '2',
                role: 'assistant',
                text: 'Sure.',
                files: [],
                runs: [{ id: 'r', title: 'Ran pnpm ui:check', state: 'completed', code: 'pnpm ui:check' }],
              },
              { id: '3', role: 'user', text: 'Now as a table with a chart', files: [] },
            ])}
            projectName="harness"
            projectPath="E:\\Projects\\harness"
            onClose={() => setSkillOpen(false)}
          />
        )}
        <NewProjectDialog open={projectOpen} onOpenChange={setProjectOpen} onCreate={() => undefined} />
        <SettingsDialog open={settingsOpen} onOpenChange={setSettingsOpen} theme={theme.mode} onSetTheme={theme.choose} />
        <AlertDialog open={deleteOpen} onOpenChange={setDeleteOpen}>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>Delete project?</AlertDialogTitle>
              <AlertDialogDescription>
                Delete "harness" and all of its sessions. This cannot be undone (files in the folder are kept).
              </AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel>Cancel</AlertDialogCancel>
              <AlertDialogAction variant="destructive" onClick={() => setDeleteOpen(false)}>
                Delete
              </AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      </div>
    </TooltipProvider>
  );
}
