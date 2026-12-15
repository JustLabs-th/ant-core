/** Match the existing Codex input limit. Text encoding is still checked by the engine. */
export const MAX_ATTACHMENT_BYTES = 10 * 1024 * 1024;
type Attachment = { name: string; size: number; type: string; lastModified: number };
function attachmentKey(file: Attachment): string {
  return JSON.stringify([file.name, file.size, file.type, file.lastModified]);
}
export function mergeAttachments<T extends Attachment>(existing: T[], incoming: T[]): { files: T[]; notices: string[] } {
  const files = [...existing];
  const seen = new Set(existing.map(attachmentKey));
  const notices: string[] = [];
  for (const file of incoming) {
    if (file.size > MAX_ATTACHMENT_BYTES) {
      notices.push(`${file.name}: exceeds 10 MB`);
      continue;
    }
    const key = attachmentKey(file);
    if (seen.has(key)) {
      notices.push(`${file.name}: already attached`);
      continue;
    }
    seen.add(key);
    files.push(file);
  }
  return { files, notices };
}
export function isNearChatEnd(scrollHeight: number, scrollTop: number, clientHeight: number): boolean {
  return scrollHeight - scrollTop - clientHeight < 80;
}
