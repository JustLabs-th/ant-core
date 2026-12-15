/** Read-only views of recorded Codex patches. These are not a live Git working-tree diff. */
export interface ReviewChange {
  path: string;
  diff: string;
  kind?: { type?: string; move_path?: string; movePath?: string };
}
export interface ReviewPatch { id: string; change: ReviewChange }
export interface ReviewFile { path: string; patches: ReviewPatch[] }
type PatchRun = { id: string; state: string; files?: ReviewChange[] };
export function collectReviewFiles(runs: PatchRun[]): ReviewFile[] {
  const grouped = new Map<string, ReviewFile>();
  for (const [runIndex, run] of runs.entries()) {
    if (run.state !== 'completed') continue;
    for (const [index, change] of (run.files ?? []).entries()) {
      if (!change.path) continue;
      const path = change.path.replace(/\\/g, '/');
      const file = grouped.get(path) ?? { path, patches: [] };
      file.patches.push({ id: JSON.stringify([run.id, runIndex, index]), change });
      grouped.set(path, file);
    }
  }
  return [...grouped.values()].sort((a, b) => a.path.localeCompare(b.path));
}

export type DiffRow = { type: 'add' | 'remove' | 'context' | 'header' | 'raw'; text: string; old?: number; next?: number };
export interface ParsedPatch { rows: DiffRow[]; added: number; removed: number; mode: 'unified' | 'file' | 'raw' }
export function parsePatch(diff: string, kind?: string): ParsedPatch {
  const lines = diff === '' ? [] : diff.replace(/\r\n/g, '\n').split('\n');
  if (lines.at(-1) === '') lines.pop();
  if (kind === 'add' || kind === 'delete') {
    const add = kind === 'add';
    return { rows: lines.map((text, index) => ({ type: add ? 'add' : 'remove', text, ...(add ? { next: index + 1 } : { old: index + 1 }) })), added: add ? lines.length : 0, removed: add ? 0 : lines.length, mode: 'file' };
  }
  let old = 0, next = 0, oldRemaining = 0, nextRemaining = 0, added = 0, removed = 0;
  let foundHunk = false, inHunk = false;
  const rows: DiffRow[] = [];
  for (const text of lines) {
    const hunk = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(text);
    if (hunk) {
      old = Number(hunk[1]); next = Number(hunk[3]);
      oldRemaining = Number(hunk[2] ?? 1); nextRemaining = Number(hunk[4] ?? 1);
      foundHunk = true; inHunk = true;
      rows.push({ type: 'header', text });
      continue;
    }
    if (inHunk && (oldRemaining > 0 || nextRemaining > 0)) {
      if (text.startsWith('+') && nextRemaining > 0) { rows.push({ type: 'add', text: text.slice(1), next: next++ }); added++; nextRemaining--; continue; }
      if (text.startsWith('-') && oldRemaining > 0) { rows.push({ type: 'remove', text: text.slice(1), old: old++ }); removed++; oldRemaining--; continue; }
      if (text.startsWith(' ') && oldRemaining > 0 && nextRemaining > 0) { rows.push({ type: 'context', text: text.slice(1), old: old++, next: next++ }); oldRemaining--; nextRemaining--; continue; }
      if (text.startsWith('\\ No newline')) { rows.push({ type: 'header', text }); continue; }
      inHunk = false;
    }
    rows.push({ type: 'header', text });
  }
  if (!foundHunk) return { rows: lines.map(text => ({ type: 'raw', text })), added: 0, removed: 0, mode: 'raw' };
  return { rows, added, removed, mode: 'unified' };
}
export function changeLabel(change: ReviewChange): string {
  if (change.kind?.type === 'add') return 'Added';
  if (change.kind?.type === 'delete') return 'Deleted';
  if (change.kind?.move_path || change.kind?.movePath) return 'Renamed';
  if (change.kind?.type === 'update') return 'Modified';
  return 'Recorded patch';
}
