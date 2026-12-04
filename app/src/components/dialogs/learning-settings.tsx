import { useEffect, useState, type ReactNode } from 'react';
import { LoaderCircle, Trash2Icon } from 'lucide-react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';

interface LessonFile {
  path: string;
  items: string[];
}
interface LessonsView {
  machine: LessonFile;
  project: LessonFile | null;
}

function Section({ title, hint, children }: { title: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2 border-b py-4 last:border-b-0">
      <h3 className="text-sm font-medium">{title}</h3>
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
      {children}
    </section>
  );
}

function LessonList({ file, onRemove }: { file: LessonFile; onRemove: (lesson: string) => void }) {
  return (
    <div className="flex flex-col gap-1">
      {file.items.length === 0 && <p className="text-sm text-muted-foreground">None yet.</p>}
      {file.items.map(lesson => (
        <div key={lesson} className="group flex items-start gap-2 rounded-md px-1 py-1 text-sm hover:bg-muted/50">
          <span className="min-w-0 flex-1">{lesson}</span>
          <Button type="button" variant="ghost" size="icon-xs" aria-label={`Delete lesson: ${lesson}`} onClick={() => onRemove(lesson)}>
            <Trash2Icon aria-hidden="true" />
          </Button>
        </div>
      ))}
      <p className="truncate text-xs text-muted-foreground" title={file.path}>{file.path}</p>
    </div>
  );
}

/** The lessons every session follows, kept under `## Lessons` in an AGENTS.md. */
export function LearningSettingsPanel({ projectPath }: { projectPath?: string }) {
  const [lessons, setLessons] = useState<LessonsView | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadLessons = () =>
    invoke<LessonsView>('lessons_list', { project: projectPath ?? null }).then(setLessons, e => setError(String(e)));
  useEffect(() => {
    if (!isTauri()) return;
    void loadLessons();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectPath]);

  if (!isTauri()) return <p className="text-sm text-muted-foreground">Open the Ant Code app to see these.</p>;
  const remove = (path: string, lesson: string) =>
    void invoke('lesson_remove', { path, lesson }).then(loadLessons, e => setError(String(e)));

  return (
    <div>
      <p className="text-sm text-muted-foreground">
        When ant fixes a problem after a failed attempt, it can note the fix as a lesson in the project's AGENTS.md. Every later session reads them.
      </p>
      {error && <p role="alert" className="mt-2 text-sm text-destructive">{error}</p>}
      <Section title="Lessons on this machine" hint="Shell, OS and installed tools; used in every project.">
        {lessons ? <LessonList file={lessons.machine} onRemove={l => remove(lessons.machine.path, l)} /> : <LoaderCircle className="size-4 animate-spin" />}
      </Section>
      <Section title="Lessons in this project" hint={projectPath ? undefined : 'Open a project to see its lessons.'}>
        {lessons?.project && <LessonList file={lessons.project} onRemove={l => remove(lessons.project!.path, l)} />}
      </Section>
    </div>
  );
}
