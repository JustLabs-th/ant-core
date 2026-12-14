import type { Project } from '@/components/dialogs/new-project-dialog';
import type { Worker } from '@/lib/workers';

// A worker is a place in the chat, like a project folder (ant-queen `docs/workers-in-drones.md`). It is shown as a
// project whose id says which worker it is, so the sidebar and the chat treat both alike; its chats run there.
// Plain values, tested with Node alone.

const PREFIX = 'worker:';

/** The worker a place is, or null for a folder on this computer. */
export const workerOf = (project: Project | null | undefined): string | null =>
  project?.id.startsWith(PREFIX) ? project.id.slice(PREFIX.length) : null;

/** A worker as a place: no folder of its own here (its chats use the worker's). */
export const placeOf = (worker: Pick<Worker, 'id' | 'label'>): Project => ({
  id: PREFIX + worker.id,
  name: worker.label,
  path: '',
  prompt: '',
});
