import { useEffect, useState } from 'react';
import { PlusIcon, SparklesIcon } from 'lucide-react';
import { invoke } from '@tauri-apps/api/core';
import { EditTextDialog } from '@/components/dialogs/edit-text-dialog';
import type { Project } from '@/components/dialogs/new-project-dialog';
import { SaveSkillDialog } from '@/components/dialogs/save-skill-dialog';
import { Input } from '@/components/ui/input';
import { codex, useCodex, type SlashCommand } from '@/lib/codex';

interface SkillText { name: string; path: string; content: string; editable: boolean }
const ITEM_ROW = 'flex w-full min-w-0 gap-2 rounded px-1 -mx-1 py-0.5 text-left text-sm hover:bg-muted';

/** The skills this project can use (its own, the user's, and shared .claude / .agents ones), with a way to add one. */
export function SkillsSettings({ project }: { project?: Project | null }) {
  const engine = useCodex();
  const [query, setQuery] = useState('');
  const [skills, setSkills] = useState<SlashCommand[]>([]);
  const [adding, setAdding] = useState(false);
  const [version, setVersion] = useState(0);
  const [editing, setEditing] = useState<SkillText | null>(null);
  const path = project?.path || '';
  async function openSkill(name: string) {
    try {
      setEditing(await invoke<SkillText>('skill_read', { project: path, name }));
    } catch (error) {
      codex.report(error);
    }
  }
  useEffect(() => {
    if (!path || engine.status !== 'ready') {
      setSkills([]);
      return;
    }
    let live = true;
    codex.commands(path).then(
      list => live && setSkills(list.filter(c => c.kind === 'skill')),
      () => live && setSkills([]),
    );
    return () => {
      live = false;
    };
  }, [path, engine.status, version]);
  const visible = skills.filter(skill => (skill.name + ' ' + skill.description).toLowerCase().includes(query.trim().toLowerCase()));
  return (
    <div className="space-y-3">
      {!project && <p className="text-sm text-muted-foreground">Select a project to see its available skills.</p>}
      {skills.length > 0 && <Input value={query} onChange={event => setQuery(event.target.value)} placeholder="Search skills" aria-label="Search skills" />}
      {project && visible.length === 0 ? (
        <p className="text-sm text-muted-foreground">{skills.length ? "No matching skills" : "No skills available"}</p>
      ) : (
        <ul className="flex flex-col">
          {visible.map(skill => (
            <li key={skill.name}>
              <button
                type="button"
                onClick={() => void openSkill(skill.name)}
                className={`${ITEM_ROW} items-baseline`}
                title={skill.description}
              >
                <SparklesIcon className="size-3.5 shrink-0 self-center text-muted-foreground" aria-hidden="true" />
                <span className="shrink-0 font-mono">/{skill.name}</span>
                <span className="min-w-0 truncate text-xs text-muted-foreground">{skill.description}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
      {project && (
        <button
          type="button"
          onClick={() => setAdding(true)}
          className="mt-1 flex w-fit items-center gap-1 rounded-md border px-2 py-1 text-xs hover:bg-muted"
        >
          <PlusIcon className="size-3.5" aria-hidden="true" />
          Add skill
        </button>
      )}
      {adding && project && (
        <SaveSkillDialog
          draft={{ name: '', description: '', body: '' }}
          title="Add skill"
          subtitle="Write the name, description and steps of the skill, then choose whether it belongs to this project or to all projects"
          projectName={project.name}
          projectPath={project.path || null}
          onClose={() => {
            setAdding(false);
            setVersion(v => v + 1);
          }}
        />
      )}
      {editing && (
        <EditTextDialog
          title={`/${editing.name}`}
          description={editing.editable ? editing.path : `${editing.path} · read-only`}
          initial={editing.content}
          readOnly={!editing.editable}
          rows={18}
          mono
          onSave={text => invoke('skill_write', { project: path, name: editing.name, content: text }).then(() => setVersion(v => v + 1))}
          onClose={() => setEditing(null)}
        />
      )}
    </div>
  );
}
