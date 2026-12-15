export type ErrorCategory = 'connection' | 'authentication' | 'permission' | 'rate-limit' | 'timeout' | 'validation' | 'unavailable' | 'ui' | 'unknown';
export type ErrorSource = 'Local engine' | 'Remote engine' | 'Worker discovery' | 'Interface';
const messages: Record<ErrorCategory, { title: string; guidance: string }> = {
  connection: {title:'Connection problem', guidance:'Check the connection. Reconnect to reload the session; work is not automatically resent.'},
  authentication: {title:'Authentication required', guidance:'Check your account sign-in or contact your administrator.'},
  permission: {title:'Access refused', guidance:'Check the permitted workspace or ask your administrator. Do not bypass policy.'},
  'rate-limit': {title:'Rate or usage limit', guidance:'Check your usage limits and try again when capacity is available.'},
  timeout: {title:'Request timed out', guidance:'Check the session or job status before deciding whether to submit again.'},
  validation: {title:'Request needs attention', guidance:'Review the selected model, thinking effort or input and correct it before sending.'},
  unavailable: {title:'Service unavailable', guidance:'Check service availability and refresh the status before starting work.'},
  ui: {title:'Interface could not render', guidance:'Reopen the interface. Unsaved UI state may be lost; existing work is not automatically resent.'},
  unknown: {title:'Operation failed', guidance:'Inspect the details and current session state before trying again.'},
};
export function classifyError(error: unknown, fallback: ErrorCategory = 'unknown'): ErrorCategory {
  const message = String(error).toLowerCase();
  if (/\b401\b|unauthenticated|unauthorized|sign.?in required|token expired/.test(message)) return 'authentication';
  if (/\b403\b|permission denied|access denied|forbidden|policy refused|may not drive/.test(message)) return 'permission';
  if (/\b429\b|rate.?limit|quota exceeded|budget exceeded/.test(message)) return 'rate-limit';
  if (/\b408\b|\b504\b|timed?\s*out|timeout/.test(message)) return 'timeout';
  if (/\b400\b|\b422\b|invalid|not supported|no longer supported|selected model|attachment|belongs to another session/.test(message)) return 'validation';
  if (/\b503\b|unavailable|worker offline|no authorized worker/.test(message)) return 'unavailable';
  if (/disconnect|connection|reconnect|network|econn|enotfound|failed to fetch|websocket/.test(message)) return 'connection';
  return fallback;
}
export const errorMessage = (category: ErrorCategory) => messages[category];
export interface ErrorEntry { id:number; source:ErrorSource; category:ErrorCategory; firstAt:number; lastAt:number; count:number; read:boolean }
export function appendError(entries: ErrorEntry[], source: ErrorSource, category: ErrorCategory, now: number, id: number): ErrorEntry[] {
  const existing = entries.find(item => item.source === source && item.category === category && now - item.lastAt >= 0 && now - item.lastAt <= 10000);
  if (existing) return [{...existing,lastAt:now,count:existing.count+1,read:false},...entries.filter(item=>item.id!==existing.id)].slice(0,50);
  return [{id,source,category,firstAt:now,lastAt:now,count:1,read:false},...entries].slice(0,50);
}
/** Deliberately excludes raw errors, user content, file paths, account identifiers and credentials. */
export function diagnosticSummary(entries: ErrorEntry[]): string {
  return ['Ant Code — diagnostic summary (client categories, not confirmed root causes)', ...entries.map(item=>`${new Date(item.lastAt).toISOString()} | ${item.source} | ${item.category} | count=${item.count}`)].join('\n');
}
