/** Async operations may only commit results within the connection they started in. */
export class ConnectionEpoch {
  private value = 0;
  capture() { return this.value; }
  advance() { this.value++; }
  isCurrent(value: number) { return value === this.value; }
  assertCurrent(value: number) {
    if (!this.isCurrent(value)) throw new Error('Connection changed while the request was in progress. Check session state before trying again.');
  }
}
/** A stale finally cannot release a newer lock acquired after reconnect. */
export class OperationLocks {
  private locks = new Map<string, symbol>();
  acquire(key: string) {
    if (this.locks.has(key)) throw new Error('A message is already being submitted for this session');
    const token = Symbol(key);
    this.locks.set(key, token);
    return token;
  }
  release(key: string, token: symbol) { if (this.locks.get(key) === token) this.locks.delete(key); }
  has(key: string) { return this.locks.has(key); }
  clear() { this.locks.clear(); }
}
export function nextCursor(cursor: string | null | undefined, seen: Set<string>): string | undefined {
  if (!cursor) return undefined;
  if (seen.has(cursor)) throw new Error('The engine returned a repeated pagination cursor');
  seen.add(cursor);
  return cursor;
}
export function canFinishTurn(running: string | undefined, completed: string): boolean {
  return running === completed || running === 'starting';
}
export function acceptedTurn(running: string | undefined, accepted: string, observedStatus?: string): string | undefined {
  if (running !== 'starting') return running;
  if (observedStatus && observedStatus !== 'inProgress') return undefined;
  return accepted;
}
