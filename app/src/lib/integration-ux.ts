import type { SlashCommand } from './codex';
export function matchesQuery(query: string, ...parts: (string | undefined)[]): boolean {
  const needle = query.trim().toLowerCase();
  return !needle || parts.some(part => part?.toLowerCase().includes(needle));
}
export function commandMatches<T extends Pick<SlashCommand, 'name' | 'description'>>(commands: T[], query: string): T[] {
  const needle = query.trim().replace(/^\//, '').toLowerCase();
  return commands.filter(command => matchesQuery(needle, command.name, command.description))
    .sort((a, b) => Number(!a.name.toLowerCase().startsWith(needle)) - Number(!b.name.toLowerCase().startsWith(needle)));
}
/** Insert a skill prefix while retaining the existing prompt and arguments. No execution. */
export function insertSkill(text: string, name: string): string {
  const rest = text.trimStart().replace(/^\/[^\s/]*(?:\s+|$)/, '');
  return `/${name} ${rest}`;
}
export type McpFilter = 'all' | 'connected' | 'attention' | 'inactive';
export function mcpMatches(status: string, filter: McpFilter): boolean {
  if (filter === 'all') return true;
  if (filter === 'connected') return status === 'connected';
  if (filter === 'inactive') return ['disabled', 'cancelled', 'notStarted'].includes(status);
  return !['connected', 'disabled', 'cancelled', 'notStarted'].includes(status);
}
