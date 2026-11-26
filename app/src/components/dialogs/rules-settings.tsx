import { useEffect, useState, type ReactNode } from 'react';
import { CheckIcon, LoaderCircle, PlusIcon, Trash2Icon } from 'lucide-react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';

interface Hook {
  matcher: string;
  command: string;
  timeoutSecs: number | null;
}

/** The user's permission rules, start mode and hooks (`~/.ant/settings.json`). */
interface Rules {
  allow: string[];
  deny: string[];
  mode: string;
  /** Keep "Always allow" answers from the permission prompt between sessions. */
  rememberApprovals: boolean;
  preTool: Hook[];
  postTool: Hook[];
}

const MODES = [
  ['default', 'Ask first', 'Ask before changing files or running commands.'],
  ['accept-edits', 'Accept edits', 'File edits in the project go ahead; commands still ask.'],
  ['plan', 'Plan only', 'Read-only: the agent can look around and propose, not change anything.'],
  ['auto', 'Auto', 'Edits, commands and MCP tools go ahead without asking. Deny rules still apply; secrets, writes outside the project, destructive commands (delete, overwrite, force-push) and web requests to a new host still ask.'],
] as const;

const RULE_HELP = 'shell(git status), shell(cargo *), read(src/**), write(.env), fetch(github.com), mcp(server)';

function Section({ title, hint, children }: { title: string; hint?: ReactNode; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-2 border-b py-4 last:border-b-0">
      <h3 className="text-sm font-medium">{title}</h3>
      {hint && <p className="text-xs text-muted-foreground">{hint}</p>}
      {children}
    </section>
  );
}

/** Loads the rules once and saves them; the backend refuses anything ant could not load. */
function useRules() {
  const [rules, setRules] = useState<Rules | null>(null);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);
  useEffect(() => {
    if (!isTauri()) return;
    invoke<Rules>('rules_read').then(setRules, error => setNote({ ok: false, text: String(error) }));
  }, []);
  async function save(next: Rules) {
    setBusy(true);
    setNote(null);
    try {
      await invoke('rules_save', { input: next });
      setRules(await invoke<Rules>('rules_read'));
      setNote({ ok: true, text: 'Saved. New sessions use these settings.' });
    } catch (error) {
      setNote({ ok: false, text: String(error) });
    } finally {
      setBusy(false);
    }
  }
  return { rules, setRules, busy, note, save };
}

function Footer({ busy, note, onSave }: { busy: boolean; note: { ok: boolean; text: string } | null; onSave: () => void }) {
  return (
    <>
      <div className="flex items-center gap-2 pt-4">
        <Button type="button" disabled={busy} onClick={onSave}>
          {busy ? <LoaderCircle className="animate-spin" aria-hidden="true" /> : <CheckIcon aria-hidden="true" />}
          Save
        </Button>
        <span className="ml-auto text-xs text-muted-foreground">Saved in ~/.ant/settings.json. A project&apos;s own .ant/settings.json can only add Never allow rules; its Always allow rules are ignored.</span>
      </div>
      {note && (
        <p role={note.ok ? 'status' : 'alert'} className={`mt-3 text-sm break-words ${note.ok ? 'text-muted-foreground' : 'text-destructive'}`}>
          {note.text}
        </p>
      )}
    </>
  );
}

function Gate({ rules, note, children }: { rules: Rules | null; note: { ok: boolean; text: string } | null; children: (rules: Rules) => ReactNode }) {
  if (!isTauri()) return <p className="text-sm text-muted-foreground">Open the Ant Code app to change these settings.</p>;
  if (!rules) return <p className="text-sm text-muted-foreground">{note?.text ?? 'Loading…'}</p>;
  return <>{children(rules)}</>;
}

/** An editable list of rules: one text box per rule, with add and remove. */
function RuleList({ label, rules, onChange }: { label: string; rules: string[]; onChange: (rules: string[]) => void }) {
  return (
    <div className="flex flex-col gap-1.5">
      {rules.length === 0 && <p className="text-sm text-muted-foreground">None.</p>}
      {rules.map((rule, index) => (
        <div key={index} className="flex gap-1.5">
          <Input
            aria-label={`${label} rule ${index + 1}`}
            value={rule}
            placeholder="shell(cargo *)"
            onChange={event => onChange(rules.map((r, i) => (i === index ? event.target.value : r)))}
            className="font-mono text-xs"
          />
          <Button type="button" variant="ghost" size="icon" aria-label={`Remove ${label} rule ${index + 1}`} onClick={() => onChange(rules.filter((_, i) => i !== index))}>
            <Trash2Icon aria-hidden="true" />
          </Button>
        </div>
      ))}
      <Button type="button" variant="outline" size="sm" className="w-fit" onClick={() => onChange([...rules, ''])}>
        <PlusIcon aria-hidden="true" />
        Add {label.toLowerCase()} rule
      </Button>
    </div>
  );
}

/** What `grants_list` returns; `grant` is sent back unchanged to forget it. */
interface WorkspaceGrants {
  workspace: string;
  grants: { grant: unknown; label: string }[];
}

/** The answers the user gave with "Always allow", per project, each one removable. */
function RememberedList() {
  const [items, setItems] = useState<WorkspaceGrants[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () => invoke<WorkspaceGrants[]>('grants_list').then(setItems, e => setError(String(e)));
  useEffect(() => {
    if (isTauri()) void load();
  }, []);
  async function run(action: Promise<unknown>) {
    setError(null);
    try {
      await action;
    } catch (e) {
      setError(String(e));
    }
    await load();
  }
  if (!items) return error ? <p role="alert" className="text-sm text-destructive break-words">{error}</p> : null;
  return (
    <div className="flex flex-col gap-2">
      {items.length === 0 && <p className="text-sm text-muted-foreground">Nothing remembered yet.</p>}
      {items.map(w => (
        <div key={w.workspace} className="flex flex-col gap-1 rounded-md border p-2">
          <span className="font-mono text-xs break-all text-muted-foreground">{w.workspace}</span>
          {w.grants.map((g, index) => (
            <div key={index} className="flex items-center gap-1.5">
              <span className="min-w-0 flex-1 text-sm break-words">Allowed: {g.label}</span>
              <Button
                type="button"
                variant="ghost"
                size="icon"
                aria-label={`Forget: ${g.label}`}
                onClick={() => void run(invoke('grants_revoke', { workspace: w.workspace, grant: g.grant }))}
              >
                <Trash2Icon aria-hidden="true" />
              </Button>
            </div>
          ))}
        </div>
      ))}
      {items.length > 0 && (
        <Button type="button" variant="outline" size="sm" className="w-fit" onClick={() => void run(invoke('grants_clear'))}>
          <Trash2Icon aria-hidden="true" />
          Forget all
        </Button>
      )}
      {error && <p role="alert" className="text-sm text-destructive break-words">{error}</p>}
    </div>
  );
}

export function PermissionsSettingsPanel() {
  const { rules, setRules, busy, note, save } = useRules();
  return (
    <Gate rules={rules} note={note}>
      {r => (
        <div>
          <Section title="Start in" hint="The permission mode new sessions start with. You can switch it any time under the input.">
            <div className="flex flex-col gap-1.5" role="radiogroup" aria-label="Start in">
              {MODES.map(([value, label, help]) => (
                <label key={value} className="flex cursor-pointer items-start gap-2 text-sm">
                  <input type="radio" name="mode" className="mt-1" checked={r.mode === value} onChange={() => setRules({ ...r, mode: value })} />
                  <span>
                    {label}
                    <span className="block text-xs text-muted-foreground">{help}</span>
                  </span>
                </label>
              ))}
            </div>
          </Section>
          <Section
            title="Remember my approvals"
            hint="When you choose “Always allow” in a permission prompt, ant keeps that answer for the project, so it does not ask again next time. Secrets, writes outside the project and destructive commands always ask."
          >
            <label className="flex cursor-pointer items-center gap-2 text-sm">
              <input type="checkbox" checked={r.rememberApprovals} onChange={event => setRules({ ...r, rememberApprovals: event.target.checked })} />
              Remember “Always allow” answers between sessions
            </label>
            <RememberedList />
            {!r.rememberApprovals && <p className="text-xs text-muted-foreground">Off: answers last for one conversation. What is listed above is kept, but not used.</p>}
          </Section>
          <Section title="Always allow" hint={<>Runs without asking. For example {RULE_HELP}. <code>*</code> matches anything.</>}>
            <RuleList label="Allow" rules={r.allow} onChange={allow => setRules({ ...r, allow })} />
          </Section>
          <Section title="Never allow" hint="Refused without asking, even if an allow rule matches. Use it for secrets and dangerous commands.">
            <RuleList label="Deny" rules={r.deny} onChange={deny => setRules({ ...r, deny })} />
          </Section>
          <Footer busy={busy} note={note} onSave={() => void save(r)} />
        </div>
      )}
    </Gate>
  );
}

function HookList({ label, hooks, onChange }: { label: string; hooks: Hook[]; onChange: (hooks: Hook[]) => void }) {
  const set = (index: number, patch: Partial<Hook>) => onChange(hooks.map((h, i) => (i === index ? { ...h, ...patch } : h)));
  return (
    <div className="flex flex-col gap-2">
      {hooks.length === 0 && <p className="text-sm text-muted-foreground">None.</p>}
      {hooks.map((hook, index) => (
        <div key={index} className="flex flex-col gap-1.5 rounded-md border p-2">
          <div className="flex gap-1.5">
            <Input
              aria-label={`${label} hook ${index + 1} tools`}
              value={hook.matcher}
              placeholder="Tools (regex), empty for all, e.g. write_file|edit_file"
              onChange={event => set(index, { matcher: event.target.value })}
              className="font-mono text-xs"
            />
            <Input
              aria-label={`${label} hook ${index + 1} timeout`}
              type="number"
              min={1}
              value={hook.timeoutSecs ?? ''}
              placeholder="Timeout s"
              onChange={event => set(index, { timeoutSecs: event.target.value ? Math.max(1, Math.floor(Number(event.target.value))) : null })}
              className="w-28 text-xs"
            />
            <Button type="button" variant="ghost" size="icon" aria-label={`Remove ${label} hook ${index + 1}`} onClick={() => onChange(hooks.filter((_, i) => i !== index))}>
              <Trash2Icon aria-hidden="true" />
            </Button>
          </div>
          <Input
            aria-label={`${label} hook ${index + 1} command`}
            value={hook.command}
            placeholder="Command, e.g. cargo fmt"
            onChange={event => set(index, { command: event.target.value })}
            className="font-mono text-xs"
          />
        </div>
      ))}
      <Button type="button" variant="outline" size="sm" className="w-fit" onClick={() => onChange([...hooks, { matcher: '', command: '', timeoutSecs: null }])}>
        <PlusIcon aria-hidden="true" />
        Add {label.toLowerCase()} hook
      </Button>
    </div>
  );
}

export function HooksSettingsPanel() {
  const { rules, setRules, busy, note, save } = useRules();
  return (
    <Gate rules={rules} note={note}>
      {r => (
        <div>
          <p className="text-sm text-muted-foreground">
            Commands ant runs around a tool call, in the project folder. They get the call as JSON on stdin and <code>ANT_TOOL_NAME</code> in the environment.
          </p>
          <Section title="Before a tool runs" hint="Exit 0 carries on. Exit 2 blocks the call and tells the model why (what the hook printed). Any other failure only warns you.">
            <HookList label="Before" hooks={r.preTool} onChange={preTool => setRules({ ...r, preTool })} />
          </Section>
          <Section title="After a tool runs" hint="For example, format files after an edit. Exit 2 sends what the hook printed to the model as feedback. Timeout defaults to 60 s, at most 600.">
            <HookList label="After" hooks={r.postTool} onChange={postTool => setRules({ ...r, postTool })} />
          </Section>
          <Footer busy={busy} note={note} onSave={() => void save(r)} />
        </div>
      )}
    </Gate>
  );
}
