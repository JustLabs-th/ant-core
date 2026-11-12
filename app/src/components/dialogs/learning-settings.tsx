import { useEffect, useState, type ReactNode } from 'react';
import { LoaderCircle, Sparkles, Trash2Icon } from 'lucide-react';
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
interface Suggestion {
  steps: string[];
  times: number;
  prompts: string[];
  example: string[];
  calls: number;
  seconds: number | null;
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

/** The chat request that turns a repeated piece of work into a project skill. */
export function skillRequest(s: Suggestion): string {
  const cost = `about ${Math.round(s.calls)} tool calls${s.seconds ? ` and ${Math.round(s.seconds)} s` : ''} each time`;
  return [
    'Make a project skill from work that keeps repeating in this project (found in the session logs).',
    `Steps each time: ${s.steps.join(' → ')}`,
    `It came up ${s.times} times (${cost}), for: ${s.prompts.map(p => `"${p}"`).join('; ')}`,
    'One time it went like this:',
    ...s.example.map(e => `- ${e}`),
    '',
    'Look at the files and scripts involved, then save the skill with create_skill (scope project): the quickest way to do this kind of task here, with the exact commands, files and the checks that prove it worked. Leave out the trial and error, and keep it short.',
  ].join('\n');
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

/** Lessons ant has saved, and skills suggested from work that repeated. */
export function LearningSettingsPanel({ projectPath, onDraft }: { projectPath?: string; onDraft?: (text: string) => void }) {
  const [lessons, setLessons] = useState<LessonsView | null>(null);
  const [suggestions, setSuggestions] = useState<Suggestion[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadLessons = () =>
    invoke<LessonsView>('lessons_list', { project: projectPath ?? null }).then(setLessons, e => setError(String(e)));
  useEffect(() => {
    if (!isTauri()) return;
    void loadLessons();
    if (projectPath) invoke<Suggestion[]>('skill_suggestions', { project: projectPath }).then(setSuggestions, e => setError(String(e)));
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectPath]);

  if (!isTauri()) return <p className="text-sm text-muted-foreground">Open the Ant Code app to see these.</p>;
  const remove = (path: string, lesson: string) =>
    void invoke('lesson_remove', { path, lesson }).then(loadLessons, e => setError(String(e)));

  return (
    <div>
      <p className="text-sm text-muted-foreground">
        When ant fixes a problem after a failed attempt, it can save the fix as a lesson. You approve each one, and every later session follows them.
      </p>
      {error && <p role="alert" className="mt-2 text-sm text-destructive">{error}</p>}
      <Section title="Lessons on this machine" hint="Shell, OS and installed tools; used in every project.">
        {lessons ? <LessonList file={lessons.machine} onRemove={l => remove(lessons.machine.path, l)} /> : <LoaderCircle className="size-4 animate-spin" />}
      </Section>
      <Section title="Lessons in this project" hint={projectPath ? undefined : 'Open a project to see its lessons.'}>
        {lessons?.project && <LessonList file={lessons.project} onRemove={l => remove(lessons.project!.path, l)} />}
      </Section>
      <Section
        title="Suggested skills"
        hint="Work that repeated in this project's sessions. Make it a skill and next time ant follows it instead of working it out again."
      >
        {!projectPath && <p className="text-sm text-muted-foreground">Open a project to see suggestions.</p>}
        {projectPath && suggestions === null && <LoaderCircle className="size-4 animate-spin" />}
        {suggestions?.length === 0 && <p className="text-sm text-muted-foreground">Nothing has repeated yet.</p>}
        <ul className="flex flex-col gap-2">
          {suggestions?.map(s => (
            <li key={s.steps.join('|') + s.times} className="flex flex-col gap-1.5 rounded-md border p-3">
              <p className="font-mono text-xs">{s.steps.join(' → ')}</p>
              <p className="text-xs text-muted-foreground">
                {s.times} times · about {Math.round(s.calls)} calls{s.seconds ? ` · ${Math.round(s.seconds)} s` : ''} each
              </p>
              <p className="line-clamp-2 text-xs text-muted-foreground">{s.prompts.map(p => `“${p}”`).join(' · ')}</p>
              <Button type="button" size="sm" variant="outline" className="w-fit" disabled={!onDraft} onClick={() => onDraft?.(skillRequest(s))}>
                <Sparkles aria-hidden="true" />
                Make skill
              </Button>
            </li>
          ))}
        </ul>
      </Section>
    </div>
  );
}
