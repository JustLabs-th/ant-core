/** The parts of a command item that say what was run. */
export interface CommandItem {
  command?: string;
  commandActions?: { command?: string }[];
}

/**
 * A command the agent ran, as a person would type it. Codex runs each command through a shell and reports that
 * whole line as `command` (`"C:\\…\\powershell.exe" -Command '…'`); the command itself is in `commandActions`. The
 * Ant engine reports only `command`, already as typed.
 */
export function commandText(item: CommandItem): string {
  const typed = (item.commandActions ?? []).map(action => action.command?.trim() ?? '').filter(Boolean);
  return typed.length ? typed.join(' && ') : (item.command ?? '');
}

/** A `/` command as the window lists it. */
export interface Command {
  name: string;
  kind: string;
  path?: string;
}

/** The skill a message picks by starting with `/name`, with the SKILL.md Codex should load; none otherwise. */
export function pickedSkill(text: string, commands: Command[]): { name: string; path: string } | undefined {
  const name = /^\/(\S+)/.exec(text.trim())?.[1];
  const skill = commands.find(command => command.kind === 'skill' && command.name === name && command.path);
  return skill ? { name: skill.name, path: skill.path! } : undefined;
}

/**
 * The turn an engine notification belongs to. One without a turn id belongs to the running turn, unless that turn
 * has not been given an id yet (`starting`): a thread-wide notice then must not make a turn of its own, which would
 * sit on screen as a second turn that never ends.
 */
export function turnOf(params: { turnId?: string; turn?: { id?: string } }, running: string | undefined): string | undefined {
  const own = params.turnId || params.turn?.id;
  if (own) return own;
  return running === 'starting' ? undefined : running;
}
