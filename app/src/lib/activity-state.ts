import type { WorkStep } from '../components/chat/work-log';
import type { SandboxRunState, SandboxRunData } from '../components/chat/sandbox-run';

export function workStatusLabel(status: WorkStep['status']): string {
  return { running: 'Running', done: 'Completed', failed: 'Error', stopped: 'Stopped' }[status];
}
export function activityCounts(steps: Pick<WorkStep, 'status'>[]) {
  const counts = { total: steps.length, running: 0, done: 0, failed: 0, stopped: 0 };
  for (const step of steps) counts[step.status]++;
  return counts;
}
export function activitySummary(counts: ReturnType<typeof activityCounts>): string {
  return ([['running', 'running'], ['done', 'done'], ['failed', 'errors'], ['stopped', 'stopped']] as const)
    .filter(([key]) => counts[key] > 0)
    .map(([key, label]) => `${counts[key]} ${label}`).join(' · ') || 'No activity';
}
export function runStateFromWork(status: WorkStep['status']): SandboxRunState {
  const states: Record<WorkStep['status'], SandboxRunState> = { running: 'running', done: 'completed', failed: 'error', stopped: 'stopped' };
  return states[status];
}
export function runStatusLabel(state: SandboxRunState): string {
  return { running: 'Running', completed: 'Completed', error: 'Error', stopped: 'Stopped' }[state];
}
export type RunFilter = 'all' | SandboxRunState;
export function runCounts(runs: Pick<SandboxRunData, 'state'>[]) {
  const counts = { running: 0, completed: 0, error: 0, stopped: 0 };
  for (const run of runs) counts[run.state]++;
  return counts;
}
export function filterRuns<T extends Pick<SandboxRunData, 'state'>>(runs: T[], filter: RunFilter): T[] {
  return filter === 'all' ? runs : runs.filter(run => run.state === filter);
}
