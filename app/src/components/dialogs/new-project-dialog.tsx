import { useState, type FormEvent } from 'react';
import { isTauri } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import { FolderOpen } from 'lucide-react';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import { Textarea } from '@/components/ui/textarea';
import { samePath } from '@/lib/workspace';

export interface Project {
  id: string;
  name: string;
  prompt: string;
  path: string;
}

interface NewProjectDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onCreate: (project: Project) => void;
  existingProjects?: Project[];
}

export function NewProjectDialog({ open: isOpen, onOpenChange, onCreate, existingProjects = [] }: NewProjectDialogProps) {
  const [name, setName] = useState('');
  const [prompt, setPrompt] = useState('');
  const [folder, setFolder] = useState('');
  const duplicate = folder.trim() ? existingProjects.find(project => samePath(project.path, folder.trim())) : undefined;

  function reset() {
    setName('');
    setPrompt('');
    setFolder('');
  }

  function handleOpenChange(next: boolean) {
    if (!next) reset();
    onOpenChange(next);
  }

  async function chooseFolder() {
    const selected = await open({ directory: true, multiple: false, title: 'Choose the project folder' });
    if (typeof selected === 'string') setFolder(selected);
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const trimmed = name.trim();
    if (!trimmed || !folder.trim() || duplicate) return;
    onCreate({
      id: crypto.randomUUID(),
      name: trimmed,
      prompt: prompt.trim(),
      path: folder.trim(),
    });
    reset();
    onOpenChange(false);
  }

  return (
    <Dialog open={isOpen} onOpenChange={handleOpenChange}>
      <DialogContent>
        <form onSubmit={submit} className="flex flex-col gap-4">
          <DialogHeader>
            <DialogTitle>New project</DialogTitle>
            <DialogDescription>Give the project a name and a prompt, and choose its local folder.</DialogDescription>
          </DialogHeader>

          <div className="flex flex-col gap-4 px-4">
            <div className="flex flex-col gap-1.5">
              <label htmlFor="project-name" className="text-xs font-medium">
                Project name
              </label>
              <Input
                id="project-name"
                autoFocus
                required
                value={name}
                onChange={event => setName(event.target.value)}
                placeholder="e.g. ant UI"
              />
            </div>

            <div className="flex flex-col gap-1.5">
              <label htmlFor="project-prompt" className="text-xs font-medium">
                Project prompt
              </label>
              <Textarea
                id="project-prompt"
                value={prompt}
                onChange={event => setPrompt(event.target.value)}
                rows={4}
                placeholder="Describe the goal and context of this project"
              />
            </div>

            <div className="flex flex-col gap-1.5">
              <span className="text-xs font-medium">Local folder</span>
              <div className="flex items-center gap-2">
                <Input
                  aria-label="Project folder"
                  className="min-w-0 flex-1"
                  value={folder}
                  onChange={event => setFolder(event.target.value)}
                  placeholder="Absolute project path"
                />
                <Button
                  type="button"
                  variant="outline"
                  onClick={() => void chooseFolder()}
                  disabled={!isTauri()}
                  title={isTauri() ? undefined : 'Choosing a folder works only in the desktop app'}
                >
                  <FolderOpen aria-hidden="true" />
                  Choose folder
                </Button>
              </div>
            </div>
          </div>

          {duplicate && <p role="alert" className="px-4 text-sm text-destructive">This folder is already registered as {duplicate.name}.</p>}
          <DialogFooter>
            <Button type="button" variant="outline" onClick={() => handleOpenChange(false)}>
              Cancel
            </Button>
            <Button type="submit" disabled={!name.trim() || !folder.trim() || !!duplicate}>
              Create project
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
