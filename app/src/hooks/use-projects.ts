import { useEffect, useState } from 'react';
import type { Project } from '@/components/dialogs/new-project-dialog';
import { codex, type useCodex } from '@/lib/codex';

const PROJECTS_KEY = 'ant.projects.v1';
const ACTIVE_PROJECT_KEY = 'ant.projects.active.v1';

function readProjects(): Project[] {
  try {
    const data: unknown = JSON.parse(localStorage.getItem(PROJECTS_KEY) || '[]');
    if (!Array.isArray(data)) return [];
    return data.filter(
      (item): item is Project =>
        !!item &&
        typeof item === 'object' &&
        typeof item.id === 'string' &&
        typeof item.name === 'string' &&
        typeof item.path === 'string' &&
        typeof item.prompt === 'string',
    );
  } catch {
    return [];
  }
}

type Engine = Pick<ReturnType<typeof useCodex>, 'status' | 'info'>;

/**
 * The projects Ant Code knows about and which one is open. They are kept in local storage; ant owns
 * the sessions. Projects are only ever added by the user (Add project): none appear on their own.
 */
export function useProjects(engine: Engine) {
  const [projects, setProjects] = useState<Project[]>(readProjects);
  const [activeProjectId, setActiveProjectId] = useState<string | null>(() => {
    const available = readProjects();
    try {
      const saved = localStorage.getItem(ACTIVE_PROJECT_KEY);
      if (available.some(project => project.id === saved)) return saved;
    } catch { /* fall back to first project */ }
    return available[0]?.id || null;
  });

  useEffect(() => {
    try {
      if (activeProjectId) localStorage.setItem(ACTIVE_PROJECT_KEY, activeProjectId);
      else localStorage.removeItem(ACTIVE_PROJECT_KEY);
    } catch { /* keep in memory */ }
  }, [activeProjectId]);

  useEffect(() => {
    try {
      localStorage.setItem(PROJECTS_KEY, JSON.stringify(projects));
    } catch {
      /* keep in memory */
    }
  }, [projects]);

  // Ask ant for the sessions of every project folder once it is connected.
  const projectPaths = projects
    .map(project => project.path)
    .filter(Boolean)
    .sort()
    .join('\0');
  useEffect(() => {
    if (engine.status !== 'ready') return;
    void Promise.all(
      projectPaths
        .split('\0')
        .filter(Boolean)
        .map(path => codex.loadProject(path)),
    ).catch(codex.report);
  }, [engine.status, projectPaths]);

  const activeProject = projects.find(item => item.id === activeProjectId) ?? null;
  return { projects, setProjects, activeProjectId, setActiveProjectId, activeProject };
}
