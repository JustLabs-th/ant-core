import type { Job, JobRun, JobDraft } from './job-draft';
import type { When } from './schedule';

export type JobFilter = 'all' | 'enabled' | 'paused' | 'schedule' | 'webhook';
export type RunFilter = 'all' | 'running' | 'completed' | 'attention';
type WorkerName = { id: string; label: string };
const matches = (query: string, ...parts: string[]) => parts.join(' ').toLowerCase().includes(query.trim().toLowerCase());
export function dashboardJobs(jobs: Job[], query: string, filter: JobFilter, workerId: string, workers: WorkerName[]): Job[] {
  return jobs.filter(job => (!workerId || job.worker_id === workerId)
    && (filter === 'all' || (filter === 'enabled' ? job.enabled : filter === 'paused' ? !job.enabled : job.trigger === filter))
    && matches(query, job.name, job.prompt, job.description, job.worker_id, workers.find(w => w.id === job.worker_id)?.label ?? ''));
}
export function upcomingJobs(jobs: Job[]): Job[] {
  return jobs.filter(job => job.enabled && job.trigger === 'schedule' && !!job.next_run_at && Number.isFinite(Date.parse(job.next_run_at)))
    .sort((a,b) => Date.parse(a.next_run_at!) - Date.parse(b.next_run_at!));
}
export function matchesRun(status: string, filter: RunFilter): boolean {
  return filter === 'all' || (filter === 'attention' ? !['running','completed'].includes(status) : status === filter);
}
export function runTone(status: string): 'outline' | 'secondary' | 'destructive' {
  return status === 'completed' ? 'secondary' : ['running','skipped'].includes(status) ? 'outline' : 'destructive';
}
export function sortRuns(runs: JobRun[]): JobRun[] {
  return [...runs].sort((a,b) => (Date.parse(b.started_at) || 0) - (Date.parse(a.started_at) || 0));
}
export function durationLabel(start: string, end: string | null): string {
  if (!end) return 'Not ended';
  const ms = Date.parse(end) - Date.parse(start);
  if (!Number.isFinite(ms) || ms < 0) return 'Unknown';
  const sec = Math.floor(ms / 1000);
  return sec < 60 ? `${sec}s` : `${Math.floor(sec / 60)}m ${sec % 60}s`;
}
export function validateWhen(when: When): string {
  if ('time' in when && !/^([01]\d|2[0-3]):[0-5]\d$/.test(when.time)) return 'Enter a valid time.';
  if (when.kind === 'weekly' && (!when.days.length || when.days.some(day => !Number.isInteger(day) || day < 0 || day > 6))) return 'Choose at least one valid weekday.';
  if (when.kind === 'hourly' && (!Number.isInteger(when.minute) || when.minute < 0 || when.minute > 59)) return 'Enter a minute from 0 to 59.';
  if (when.kind === 'minutes' && (!Number.isInteger(when.minutes) || when.minutes < 1 || when.minutes > 59)) return 'Enter a valid minute interval.';
  if (when.kind === 'cron' && when.cron.trim().split(/\s+/).length !== 5) return 'Enter a five-field cron expression.';
  if (when.kind === 'once' && (!when.at || !Number.isFinite(Date.parse(when.at)))) return 'Choose a valid date and time.';
  return '';
}
export function validateJobFields(draft: JobDraft): string {
  if (!draft.name.trim() || !draft.prompt.trim() || !draft.workerId) return 'Name, worker and prompt are required.';
  const minutes = Number(draft.timeLimitMinutes);
  if (!Number.isInteger(minutes) || minutes < 1 || minutes > 120) return 'Time limit must be a whole number from 1 to 120 minutes.';
  if (draft.trigger === 'schedule') {
    if (!draft.timeZone.trim()) return 'Choose a time zone.';
    try { new Intl.DateTimeFormat('en', { timeZone: draft.timeZone.trim() }); } catch { return 'Enter a valid time zone, such as Asia/Bangkok.'; }
  }
  return '';
}
export function filterTasks<T extends {id:string;title:string;description:string;cwd:string;enabled:boolean;nextRun?:number|null}>(tasks:T[],query:string,onlyEnabled:boolean,editingId?:string):T[] {
  return tasks.filter(task => task.id === editingId || ((!onlyEnabled || task.enabled) && matches(query,task.title,task.description,task.cwd)))
    .sort((a,b) => (a.enabled && a.nextRun ? a.nextRun : Infinity) - (b.enabled && b.nextRun ? b.nextRun : Infinity));
}
