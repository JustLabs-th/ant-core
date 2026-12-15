import type { Project } from '../components/dialogs/new-project-dialog';
import type { Session } from '../components/layout/app-sidebar';

export function samePath(left: string, right: string) {
  const normalize = (path: string) => {
    const value = path.replace(/^\\\\\?\\/, '').replace(/\\/g, '/').replace(/\/+/g, '/').replace(/\/$/, '');
    return /^[a-z]:/i.test(value) ? value.toLowerCase() : value;
  };
  return normalize(left) === normalize(right);
}

export function promoteRecentProject<T extends { id: string }>(projects: T[], id: string): T[] {
  const index = projects.findIndex(project => project.id === id);
  return index > 0 ? [projects[index], ...projects.slice(0, index), ...projects.slice(index + 1)] : projects;
}
export type WorkspaceScope = 'all' | 'local' | 'remote';
interface WorkspaceResult {
  key: string; project: Project; session?: Session; remote: boolean; online?: boolean; title: string; subtitle: string;
}
export function workspaceResults(projects: Project[], workers: { place: Project; online: boolean }[], sessions: Record<string, Session[]>, query: string, scope: WorkspaceScope): WorkspaceResult[] {
  const places = [
    ...(scope !== 'remote' ? projects.map(project => ({ project, remote: false, online: undefined })) : []),
    ...(scope !== 'local' ? workers.map(worker => ({ project: worker.place, remote: true, online: worker.online })) : []),
  ];
  const placeRows = places.map(place => ({ ...place, key: JSON.stringify(['place', place.project.id]), title: place.project.name, subtitle: place.remote ? 'Remote worker' : place.project.path || 'Local project' }));
  const chats = places.flatMap(place => (sessions[place.project.id] ?? []).map(session => ({
    ...place, session, key: JSON.stringify(['session', place.project.id, session.id]), title: session.title,
    subtitle: `${place.project.name} · ${place.remote ? 'Remote worker' : place.project.path || 'Local project'}`,
  }))).sort((a, b) => (b.session.updatedAt ?? 0) - (a.session.updatedAt ?? 0));
  const needle = query.trim().toLowerCase();
  if (!needle) return [...chats.slice(0, 8), ...placeRows.slice(0, 8)];
  return [...chats, ...placeRows].filter(item => `${item.title} ${item.subtitle}`.toLowerCase().includes(needle));
}
export interface ChangedFileRow { path: string; created: boolean; }
export function changedFileRows(names: string[], created: string[], reported: string[]): ChangedFileRow[] {
  // Paths reported by the native change tracker are preferred; reported edits are a fallback.
  const normalize = (value: string) => value.replace(/\\/g, '/');
  const newPaths = new Set(created.map(normalize));
  return [...new Set((names.length ? [...names, ...created] : reported).map(normalize).filter(Boolean))]
    .sort((a, b) => a.localeCompare(b)).map(path => ({ path, created: newPaths.has(path) }));
}
