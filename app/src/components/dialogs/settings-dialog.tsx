import { useState, type ReactNode } from 'react';
import { Building2, Cpu, GraduationCap, Info, Monitor, Moon, Palette, Search, ShieldCheck, Sun, Webhook, type LucideIcon } from 'lucide-react';
import { ModelSettingsPanel } from '@/components/dialogs/model-settings';
import { HooksSettingsPanel, PermissionsSettingsPanel } from '@/components/dialogs/rules-settings';
import { LearningSettingsPanel } from '@/components/dialogs/learning-settings';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogTitle } from '@/components/ui/dialog';
import { Input } from '@/components/ui/input';
import type { ThemeMode } from '@/hooks/use-theme';
import { ScrollArea } from '@/components/ui/scroll-area';
import { CompanyAccountPanel } from '@/components/company-sign-in';
import { useCompany } from '@/lib/company';
import { checkForUpdate, installUpdate, useUpdate } from '@/lib/updates';

interface SettingsDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  theme: ThemeMode;
  onSetTheme: (theme: ThemeMode) => void;
  /** The ant engine's version number, when known. */
  engineVersion?: string;
  /** The model settings changed, so the engine has to restart to pick them up. */
  onEngineChanged?: () => void;
  /** The open project, for its lessons and suggested skills. */
  projectPath?: string;
  /** Puts text in the chat input (and closes Settings). */
  onDraft?: (text: string) => void;
}

function UpdateControl() {
  const update = useUpdate();
  if (update.status === 'available') {
    return (
      <Button size="sm" onClick={() => void installUpdate()}>
        Install {update.update.version} and restart
      </Button>
    );
  }
  const note =
    update.status === 'checking' ? 'Checking…'
    : update.status === 'installing' ? 'Installing…'
    : update.status === 'none' ? 'Up to date'
    : update.status === 'error' ? update.message
    : '';
  return (
    <div className="flex min-w-0 items-center gap-3">
      {note && <span className={`min-w-0 truncate text-sm ${update.status === 'error' ? 'text-destructive' : 'text-muted-foreground'}`} title={note}>{note}</span>}
      <Button size="sm" variant="outline" disabled={update.status === 'checking' || update.status === 'installing'} onClick={() => void checkForUpdate()}>
        Check for updates
      </Button>
    </div>
  );
}

function SettingRow({ label, description, children }: { label: string; description?: string; children: ReactNode }) {
  return (
    <div className="flex items-center justify-between gap-6 border-b py-4 last:border-b-0">
      <div className="min-w-0">
        <p className="text-sm font-medium">{label}</p>
        {description && <p className="mt-0.5 text-sm text-muted-foreground">{description}</p>}
      </div>
      <div className="shrink-0">{children}</div>
    </div>
  );
}

interface Section {
  id: string;
  label: string;
  icon: LucideIcon;
  render: (
    props: Pick<
      SettingsDialogProps,
      'theme' | 'onSetTheme' | 'engineVersion' | 'onEngineChanged' | 'projectPath' | 'onDraft'
    >,
  ) => ReactNode;
}

/** The Enterprise build has no provider setup: the company account takes its place. */
const accountSection: Section = { id: 'account', label: 'Account', icon: Building2, render: () => <CompanyAccountPanel /> };

const personalSections: Section[] = [
  {
    id: 'model',
    label: 'Model & API',
    icon: Cpu,
    render: ({ onEngineChanged }) => <ModelSettingsPanel onSaved={onEngineChanged} />,
  },
  {
    id: 'permissions',
    label: 'Permissions',
    icon: ShieldCheck,
    render: () => <PermissionsSettingsPanel />,
  },
  {
    id: 'hooks',
    label: 'Hooks',
    icon: Webhook,
    render: () => <HooksSettingsPanel />,
  },
  {
    id: 'learning',
    label: 'Learning',
    icon: GraduationCap,
    render: ({ projectPath, onDraft }) => <LearningSettingsPanel projectPath={projectPath} onDraft={onDraft} />,
  },
  {
    id: 'appearance',
    label: 'Appearance',
    icon: Palette,
    render: ({ theme, onSetTheme }) => (
      <SettingRow label="Theme" description="เลือกโหมดสีของแอป หรือให้ตามการตั้งค่าของเครื่อง">
        <div className="flex gap-1 rounded-lg bg-muted p-0.5" role="group" aria-label="Theme">
          {(
            [
              ['light', 'Light', Sun],
              ['dark', 'Dark', Moon],
              ['system', 'System', Monitor],
            ] as const
          ).map(([value, label, Icon]) => (
            <Button
              key={value}
              variant={theme === value ? 'outline' : 'ghost'}
              size="sm"
              aria-pressed={theme === value}
              onClick={() => onSetTheme(value)}
            >
              <Icon aria-hidden="true" />
              {label}
            </Button>
          ))}
        </div>
      </SettingRow>
    ),
  },
  {
    id: 'about',
    label: 'About',
    icon: Info,
    render: ({ engineVersion }) => (
      <>
        <SettingRow label="Version" description="เวอร์ชันของ ant">
          <span className="text-sm text-muted-foreground">{__APP_VERSION__}</span>
        </SettingRow>
        <SettingRow label="Updates" description="ตรวจหาเวอร์ชันใหม่ของ Ant Code">
          <UpdateControl />
        </SettingRow>
        <SettingRow label="ant engine" description="เวอร์ชันของ engine">
          <span className="text-sm text-muted-foreground">{engineVersion || '—'}</span>
        </SettingRow>
      </>
    ),
  },
];

export function SettingsDialog({
  open,
  onOpenChange,
  theme,
  onSetTheme,
  engineVersion,
  onEngineChanged,
  projectPath,
  onDraft,
}: SettingsDialogProps) {
  const [query, setQuery] = useState('');
  const enterprise = useCompany().status.enterprise;
  const sections = enterprise ? [accountSection, ...personalSections.filter(s => s.id !== 'model')] : personalSections;
  const [activeId, setActiveId] = useState(sections[0].id);
  const visible = sections.filter(item => item.label.toLowerCase().includes(query.trim().toLowerCase()));
  const active = sections.find(item => item.id === activeId) ?? sections[0];

  return (
    <Dialog
      open={open}
      onOpenChange={next => {
        if (!next) setQuery('');
        onOpenChange(next);
      }}
    >
      <DialogContent className="h-[min(80vh,640px)] max-w-4xl gap-0 overflow-hidden">
        <div className="border-b px-5 py-4">
          <DialogTitle>Settings</DialogTitle>
          <DialogDescription className="sr-only">การตั้งค่าของ ant</DialogDescription>
        </div>
        <div className="flex min-h-0 flex-1">
          <nav aria-label="Settings sections" className="flex w-56 shrink-0 flex-col gap-1 border-r p-3">
            <div className="relative mb-2">
              <Search
                className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground"
                aria-hidden="true"
              />
              <Input
                value={query}
                onChange={event => setQuery(event.target.value)}
                placeholder="Search"
                aria-label="Search settings"
                className="pl-8"
              />
            </div>
            {visible.map(item => (
              <button
                key={item.id}
                type="button"
                aria-current={item.id === active.id ? 'page' : undefined}
                onClick={() => setActiveId(item.id)}
                className={`flex items-center gap-2.5 rounded-lg px-2.5 py-2 text-left text-sm hover:bg-muted ${item.id === active.id ? 'bg-muted font-medium' : 'text-muted-foreground'}`}
              >
                <item.icon className="size-4" aria-hidden="true" />
                {item.label}
              </button>
            ))}
            {visible.length === 0 && <p className="px-2.5 py-2 text-sm text-muted-foreground">ไม่พบการตั้งค่า</p>}
          </nav>
          <ScrollArea className="min-w-0 flex-1" viewportProps={{ className: 'p-6' }}>
            <h2 className="mb-2 text-base font-semibold">{active.label}</h2>
            {active.render({ theme, onSetTheme, engineVersion, onEngineChanged, projectPath, onDraft })}
          </ScrollArea>
        </div>
      </DialogContent>
    </Dialog>
  );
}
