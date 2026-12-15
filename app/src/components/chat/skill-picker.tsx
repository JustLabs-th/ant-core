import { useState } from 'react';
import { SparklesIcon } from 'lucide-react';
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import type { SlashCommand } from '@/lib/codex';
import { commandMatches } from '@/lib/integration-ux';

export function SkillPicker({ skills, open, onOpenChange, onSelect }: { skills: SlashCommand[]; open: boolean; onOpenChange: (open: boolean) => void; onSelect: (skill: SlashCommand) => void }) {
  const [query, setQuery] = useState('');
  const visible = commandMatches(skills, query);
  return <Dialog open={open} onOpenChange={onOpenChange}>
    <DialogContent className="max-h-[80svh] max-w-lg overflow-hidden">
      <DialogHeader className="pr-12"><DialogTitle>Choose a skill</DialogTitle><DialogDescription>Insert a skill into your draft. Nothing runs until you send the message.</DialogDescription></DialogHeader>
      <div className="px-4"><Input autoFocus aria-label="Find skill" placeholder="Search name or description…" value={query} onChange={event => setQuery(event.target.value)} /></div>
      <div className="max-h-[45svh] min-h-0 overflow-auto px-3 pb-3">
        <p className="px-1 pb-2 text-xs text-muted-foreground">{visible.length} of {skills.length} skills</p>
        {visible.map(skill => <button key={skill.name + ':' + skill.path} type="button" onClick={() => onSelect(skill)} className="flex w-full gap-2 rounded-md p-2 text-left hover:bg-muted focus-visible:outline-2"><SparklesIcon className="mt-0.5 size-4 shrink-0 text-muted-foreground" aria-hidden="true" /><span className="min-w-0 flex-1"><span className="block break-words font-mono text-xs">/{skill.name}</span><span className="block break-words text-xs text-muted-foreground">{skill.description}</span></span></button>)}
        {!visible.length && <p className="p-3 text-sm text-muted-foreground">No matching skills</p>}
      </div>
    </DialogContent>
  </Dialog>;
}
