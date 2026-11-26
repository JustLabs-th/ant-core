import { ChevronDown, FilePen, ListChecks, ShieldQuestion, Zap } from 'lucide-react';
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu';
import { InputGroupButton } from '@/components/ui/input-group';
import type { Mode } from '@/lib/codex';

export const modes: { id: Mode; label: string; hint: string; icon: typeof FilePen }[] = [
  { id: 'default', label: 'Ask first', hint: 'Asks before changing files or running commands', icon: ShieldQuestion },
  { id: 'accept-edits', label: 'Accept edits', hint: 'File edits in the project go ahead; commands still ask', icon: FilePen },
  { id: 'plan', label: 'Plan', hint: 'Read-only: investigates and proposes a plan, changes nothing', icon: ListChecks },
  { id: 'auto', label: 'Auto', hint: 'Edits and commands go ahead; secrets, outside writes, destructive commands and new web hosts still ask', icon: Zap },
];

/** The next mode, for Shift+Tab. */
export function nextMode(mode: Mode): Mode {
  const i = modes.findIndex(m => m.id === mode);
  return modes[(i + 1) % modes.length].id;
}

/** How much ant may do without asking, for this chat. */
export function ModeSelector({
  mode,
  onChange,
  disabled = false,
}: {
  mode: Mode;
  onChange: (mode: Mode) => void;
  disabled?: boolean;
}) {
  const current = modes.find(m => m.id === mode) ?? modes[0];
  const Icon = current.icon;
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <InputGroupButton
            type="button"
            variant="ghost"
            size="xs"
            disabled={disabled}
            aria-label={`Mode: ${current.label}`}
            title={`${current.hint} (Shift+Tab to switch)`}
            className={mode === 'default' ? '' : 'text-foreground'}
          />
        }
      >
        <Icon aria-hidden="true" />
        {current.label}
        <ChevronDown aria-hidden="true" />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="start" side="top" className="w-72">
        <DropdownMenuRadioGroup value={mode} onValueChange={value => onChange(value as Mode)}>
          <DropdownMenuGroup>
            <DropdownMenuLabel>Mode · Shift+Tab to switch</DropdownMenuLabel>
            {modes.map(m => (
              <DropdownMenuRadioItem key={m.id} value={m.id} className="items-start">
                <span className="flex flex-col">
                  <span>{m.label}</span>
                  <span className="text-xs text-muted-foreground">{m.hint}</span>
                </span>
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuGroup>
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
