import { useEffect, useState } from 'react';
import { CheckIcon, KeyRound, ListRestart, LoaderCircle, PencilIcon, PlusIcon, Plug, Trash2Icon, XIcon } from 'lucide-react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';

type Wire = 'anthropic' | 'openai';
type KeySource = 'keychain' | 'file' | 'environment' | 'none';

interface ProviderView {
  id: string;
  name: string;
  provider: Wire;
  baseUrl: string;
  models: string[];
  keySource: KeySource;
  legacy: boolean;
}

interface ModelSettings {
  providers: ProviderView[];
  defaultModel: string;
  contextWindow: number | null;
  mediaImages: boolean;
  mediaPdf: boolean;
  thinkingBudget: number | null;
  maxSteps: number;
  maxTokens: number;
  path: string;
}

interface Preset {
  id: string;
  label: string;
  provider: Wire;
  /** Fixed endpoint; `null` means the user types it (Custom). */
  baseUrl: string | null;
  keyless?: boolean;
  models: string[];
  hint: string;
}

const PRESETS: Preset[] = [
  { id: 'anthropic', label: 'Anthropic', provider: 'anthropic', baseUrl: '', models: ['claude-opus-5-5', 'claude-sonnet-5-5', 'claude-haiku-5-5'], hint: 'api.anthropic.com' },
  { id: 'deepseek', label: 'DeepSeek', provider: 'anthropic', baseUrl: 'https://api.deepseek.com/anthropic', models: ['deepseek-chat', 'deepseek-reasoner'], hint: 'api.deepseek.com (Anthropic-compatible)' },
  { id: 'openai', label: 'OpenAI', provider: 'openai', baseUrl: 'https://api.openai.com/v1', models: [], hint: 'api.openai.com' },
  { id: 'openrouter', label: 'OpenRouter', provider: 'openai', baseUrl: 'https://openrouter.ai/api/v1', models: [], hint: 'openrouter.ai' },
  { id: 'gemini', label: 'Google Gemini', provider: 'openai', baseUrl: 'https://generativelanguage.googleapis.com/v1beta/openai', models: [], hint: 'generativelanguage.googleapis.com (OpenAI-compatible)' },
  { id: 'groq', label: 'Groq', provider: 'openai', baseUrl: 'https://api.groq.com/openai/v1', models: [], hint: 'api.groq.com' },
  { id: 'mistral', label: 'Mistral', provider: 'openai', baseUrl: 'https://api.mistral.ai/v1', models: [], hint: 'api.mistral.ai' },
  { id: 'xai', label: 'xAI', provider: 'openai', baseUrl: 'https://api.x.ai/v1', models: [], hint: 'api.x.ai' },
  { id: 'together', label: 'Together AI', provider: 'openai', baseUrl: 'https://api.together.xyz/v1', models: [], hint: 'api.together.xyz' },
  { id: 'moonshot', label: 'Moonshot (Kimi)', provider: 'openai', baseUrl: 'https://api.moonshot.ai/v1', models: [], hint: 'api.moonshot.ai' },
  { id: 'qwen', label: 'Qwen (Alibaba Cloud)', provider: 'openai', baseUrl: 'https://dashscope-intl.aliyuncs.com/compatible-mode/v1', models: [], hint: 'dashscope-intl.aliyuncs.com' },
  { id: 'ollama', label: 'Ollama', provider: 'openai', baseUrl: 'http://localhost:11434/v1', keyless: true, models: [], hint: 'Runs on this computer at localhost:11434. No key needed.' },
  { id: 'lmstudio', label: 'LM Studio', provider: 'openai', baseUrl: 'http://localhost:1234/v1', keyless: true, models: [], hint: 'Runs on this computer at localhost:1234. No key needed.' },
  { id: 'custom-openai', label: 'Custom (OpenAI-compatible)', provider: 'openai', baseUrl: null, models: [], hint: 'vLLM, gateways and other servers that speak the OpenAI API.' },
  { id: 'custom-anthropic', label: 'Custom (Anthropic-compatible)', provider: 'anthropic', baseUrl: null, models: [], hint: 'Servers that speak the Anthropic Messages API.' },
];

const norm = (url: string) => url.trim().replace(/\/+$/, '');

/** The preset these settings match; anything else is Custom. */
function presetFor(provider: Wire, baseUrl: string): Preset {
  return (
    PRESETS.find(p => p.provider === provider && p.baseUrl !== null && norm(p.baseUrl) === norm(baseUrl)) ??
    PRESETS.find(p => p.provider === provider && p.baseUrl === null)!
  );
}

const nameOf = (p: ProviderView) => p.name || presetFor(p.provider, p.baseUrl).label;

const KEY_SOURCE: Record<KeySource, string> = {
  keychain: 'Saved in the system credential store.',
  file: 'Stored as plain text in settings.json. Paste it here and save to move it to the credential store.',
  environment: 'Taken from ANTHROPIC_API_KEY in the environment.',
  none: 'No key yet.',
};

interface Draft {
  id: string;
  presetId: string;
  name: string;
  baseUrl: string;
  models: string[];
  keySource: KeySource;
}

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="flex flex-col gap-2 border-b py-4 last:border-b-0">
      <h3 className="text-sm font-medium">{title}</h3>
      {children}
    </section>
  );
}

function Spin({ on, icon }: { on: boolean; icon: React.ReactNode }) {
  return on ? <LoaderCircle className="animate-spin" aria-hidden="true" /> : <>{icon}</>;
}

/** Adds or edits one provider: endpoint, key and the models to offer. */
function ProviderEditor({ draft: initial, onDone, onCancel }: { draft: Draft; onDone: (note: string) => void; onCancel: () => void }) {
  const [draft, setDraft] = useState(initial);
  const [key, setKey] = useState('');
  const [found, setFound] = useState<string[]>([]);
  const [typed, setTyped] = useState('');
  const [busy, setBusy] = useState<'save' | 'test' | 'load' | null>(null);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);
  const preset = PRESETS.find(p => p.id === draft.presetId) ?? PRESETS[0];
  const custom = preset.baseUrl === null;
  const isNew = !draft.id;
  const input = (models = draft.models) => ({
    id: draft.id,
    name: draft.name.trim() || preset.label,
    provider: preset.provider,
    baseUrl: custom ? draft.baseUrl : (preset.baseUrl ?? ''),
    models,
  });

  const set = (change: Partial<Draft>) => {
    setDraft(current => ({ ...current, ...change }));
    setNote(null);
  };
  const choosePreset = (id: string) => {
    const next = PRESETS.find(p => p.id === id)!;
    setFound([]);
    const wasDefaultName = !draft.name || draft.name === preset.label;
    set({
      presetId: id,
      name: wasDefaultName ? next.label : draft.name,
      baseUrl: next.baseUrl ?? (custom ? draft.baseUrl : ''),
      models: isNew ? next.models.slice(0, 1) : draft.models,
    });
  };
  const toggle = (model: string) => set({ models: draft.models.includes(model) ? draft.models.filter(m => m !== model) : [...draft.models, model] });
  const withTyped = () => {
    const m = typed.trim();
    return m && !draft.models.includes(m) ? [...draft.models, m] : draft.models;
  };
  const addTyped = () => {
    set({ models: withTyped() });
    setTyped('');
  };

  async function run(kind: 'save' | 'test' | 'load', action: () => Promise<string | null>) {
    setBusy(kind);
    setNote(null);
    try {
      const text = await action();
      if (text) setNote({ ok: true, text });
    } catch (error) {
      setNote({ ok: false, text: String(error) });
    } finally {
      setBusy(null);
    }
  }
  const load = () =>
    run('load', async () => {
      const ids = await invoke<string[]>('models_list', { input: input(), key: key || null });
      setFound(ids);
      return ids.length ? `Found ${ids.length} models. Click one to add it.` : 'The provider listed no models. Type the model id below.';
    });
  const test = () =>
    run('test', async () => {
      const models = withTyped();
      return `Connected. ${models[0]} replied: ${await invoke<string>('settings_test', { input: input(models), key: key || null })}`;
    });
  const save = () =>
    run('save', async () => {
      await invoke<string>('provider_save', { input: input(withTyped()), key: key || null });
      onDone(isNew ? `Added ${input().name}.` : `Saved ${input().name}.`);
      return null;
    });

  const available = [...new Set([...found, ...preset.models])].filter(m => !draft.models.includes(m));
  return (
    <form
      className="flex flex-col gap-3 rounded-lg border p-4"
      aria-label={isNew ? 'Add provider' : 'Edit provider'}
      onSubmit={event => {
        event.preventDefault();
        void save();
      }}
    >
      <div className="flex gap-3">
        <label className="flex flex-1 flex-col gap-1.5 text-sm">
          Type
          <select
            aria-label="Provider"
            value={draft.presetId}
            onChange={e => choosePreset(e.target.value)}
            className="h-9 rounded-md border bg-transparent px-3 text-sm shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30"
          >
            {PRESETS.map(p => (
              <option key={p.id} value={p.id} className="bg-popover text-popover-foreground">
                {p.label}
              </option>
            ))}
          </select>
        </label>
        <label className="flex flex-1 flex-col gap-1.5 text-sm">
          Name
          <Input value={draft.name} onChange={e => set({ name: e.target.value })} placeholder={preset.label} aria-label="Name" />
        </label>
      </div>
      <p className="-mt-1 text-xs text-muted-foreground">{preset.hint}</p>

      {custom && (
        <label className="flex flex-col gap-1.5 text-sm">
          Base URL
          <Input value={draft.baseUrl} onChange={e => set({ baseUrl: e.target.value })} placeholder={preset.provider === 'openai' ? 'https://your-server.com/v1' : 'https://your-server.com'} spellCheck={false} aria-label="Base URL" />
        </label>
      )}

      <div className="flex flex-col gap-1.5 text-sm">
        API key
        <div className="flex gap-2">
          <Input
            type="password"
            value={key}
            onChange={e => setKey(e.target.value)}
            placeholder={draft.keySource === 'none' ? (preset.keyless ? 'Not needed' : 'Paste your key') : 'Paste a new key to replace it'}
            autoComplete="off"
            spellCheck={false}
            aria-label="API key"
          />
          {draft.keySource === 'keychain' && draft.id && (
            <Button
              type="button"
              variant="outline"
              disabled={busy !== null}
              onClick={() =>
                void run('save', async () => {
                  await invoke('provider_key_remove', { id: draft.id });
                  set({ keySource: 'none' });
                  return 'Key removed.';
                })
              }
            >
              Remove key
            </Button>
          )}
        </div>
        <span className="text-xs text-muted-foreground">{preset.keyless && draft.keySource === 'none' ? 'A local server needs no key.' : KEY_SOURCE[draft.keySource]}</span>
      </div>

      <div className="flex flex-col gap-1.5 text-sm">
        <div className="flex items-center justify-between">
          Models
          <Button type="button" size="sm" variant="outline" disabled={busy !== null} onClick={() => void load()}>
            <Spin on={busy === 'load'} icon={<ListRestart aria-hidden="true" />} />
            Load models
          </Button>
        </div>
        <div className="flex flex-wrap gap-1.5" aria-label="Registered models">
          {draft.models.map(m => (
            <span key={m} className="flex items-center gap-1 rounded-md border bg-muted/50 py-0.5 pr-0.5 pl-2 font-mono text-xs">
              {m}
              <button type="button" aria-label={`Remove ${m}`} onClick={() => toggle(m)} className="rounded p-0.5 text-muted-foreground hover:bg-muted hover:text-foreground">
                <XIcon className="size-3" aria-hidden="true" />
              </button>
            </span>
          ))}
          {draft.models.length === 0 && <span className="text-xs text-muted-foreground">No models yet.</span>}
        </div>
        {available.length > 0 && (
          <div className="max-h-40 overflow-auto rounded-md border p-1" aria-label="Available models">
            {available.map(m => (
              <button key={m} type="button" onClick={() => toggle(m)} className="flex w-full items-center gap-2 rounded px-2 py-1 text-left font-mono text-xs hover:bg-accent">
                <PlusIcon className="size-3 shrink-0" aria-hidden="true" />
                {m}
              </button>
            ))}
          </div>
        )}
        <div className="flex gap-2">
          <Input
            value={typed}
            onChange={e => setTyped(e.target.value)}
            onKeyDown={e => {
              if (e.key === 'Enter') {
                e.preventDefault();
                addTyped();
              }
            }}
            placeholder="Type a model id and press Enter"
            spellCheck={false}
            aria-label="Model id"
          />
          <Button type="button" variant="outline" onClick={addTyped} disabled={!typed.trim()}>
            Add
          </Button>
        </div>
      </div>

      <div className="flex flex-wrap items-center gap-2">
        <Button type="submit" disabled={busy !== null}>
          <Spin on={busy === 'save'} icon={<CheckIcon aria-hidden="true" />} />
          {isNew ? 'Add provider' : 'Save provider'}
        </Button>
        <Button type="button" variant="outline" disabled={busy !== null || withTyped().length === 0} onClick={() => void test()}>
          <Spin on={busy === 'test'} icon={<Plug aria-hidden="true" />} />
          Test connection
        </Button>
        <Button type="button" variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
      </div>
      {note && (
        <p role={note.ok ? 'status' : 'alert'} className={`text-sm break-words ${note.ok ? 'text-muted-foreground' : 'text-destructive'}`}>
          {note.text}
        </p>
      )}
    </form>
  );
}

/** Providers, the default model, and what ant sends: what it needs to talk to models. */
export function ModelSettingsPanel({ onSaved }: { onSaved?: () => void }) {
  const [s, setS] = useState<ModelSettings | null>(null);
  const [editing, setEditing] = useState<Draft | null>(null);
  const [general, setGeneral] = useState<Pick<ModelSettings, 'defaultModel' | 'contextWindow' | 'mediaImages' | 'mediaPdf' | 'thinkingBudget' | 'maxSteps' | 'maxTokens'> | null>(null);
  const [busy, setBusy] = useState(false);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);

  async function load() {
    const next = await invoke<ModelSettings>('settings_get');
    setS(next);
    setGeneral({ defaultModel: next.defaultModel, contextWindow: next.contextWindow, mediaImages: next.mediaImages, mediaPdf: next.mediaPdf, thinkingBudget: next.thinkingBudget, maxSteps: next.maxSteps, maxTokens: next.maxTokens });
  }
  useEffect(() => {
    if (isTauri()) void load().catch(error => setNote({ ok: false, text: String(error) }));
  }, []);

  if (!isTauri()) return <p className="text-sm text-muted-foreground">Open the Ant Code app to change these settings.</p>;
  if (!s || !general) return <p className="text-sm text-muted-foreground">{note?.text ?? 'Loading…'}</p>;

  const edit = (p: ProviderView) => {
    const preset = presetFor(p.provider, p.baseUrl);
    setEditing({ id: p.id, presetId: preset.id, name: p.name || preset.label, baseUrl: p.baseUrl, models: p.models, keySource: p.keySource });
  };
  const add = () => setEditing({ id: '', presetId: 'anthropic', name: 'Anthropic', baseUrl: '', models: ['claude-sonnet-5-5'], keySource: 'none' });
  const afterChange = async (text: string) => {
    setEditing(null);
    await load();
    onSaved?.();
    setNote({ ok: true, text: `${text} New sessions use these settings.` });
  };
  async function act(action: () => Promise<unknown>, text: string) {
    setBusy(true);
    setNote(null);
    try {
      await action();
      await afterChange(text);
    } catch (error) {
      setNote({ ok: false, text: String(error) });
    } finally {
      setBusy(false);
    }
  }
  const remove = (p: ProviderView) => {
    if (!window.confirm(`Remove ${nameOf(p)} and its stored key?`)) return;
    void act(() => invoke('provider_remove', { id: p.id }), `Removed ${nameOf(p)}.`);
  };
  const saveGeneral = () => void act(() => invoke('settings_put', { input: general }), 'Saved.');

  return (
    <div>
      <Section title="Providers">
        {s.providers.length === 0 && !editing && <p className="text-sm text-muted-foreground">No providers yet. Add one to start chatting.</p>}
        <ul className="flex flex-col gap-2">
          {s.providers.map(p =>
            editing && editing.id === p.id ? (
              <li key={p.id}>
                <ProviderEditor draft={editing} onDone={text => void afterChange(text)} onCancel={() => setEditing(null)} />
              </li>
            ) : (
              <li key={p.id} className="flex items-center gap-3 rounded-lg border px-3 py-2" data-provider-id={p.id}>
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2 text-sm font-medium">
                    {nameOf(p)}
                    {p.legacy && <span className="rounded bg-muted px-1.5 text-[10px] font-normal text-muted-foreground">from the old api section · edit and save to keep</span>}
                  </div>
                  <div className="truncate text-xs text-muted-foreground">
                    {p.models.length} {p.models.length === 1 ? 'model' : 'models'} · {p.baseUrl || presetFor(p.provider, p.baseUrl).hint} ·{' '}
                    {p.keySource === 'none' ? 'no key' : p.keySource === 'keychain' ? 'key saved' : `key in ${p.keySource}`}
                  </div>
                </div>
                <Button size="sm" variant="ghost" aria-label={`Edit ${nameOf(p)}`} disabled={busy} onClick={() => edit(p)}>
                  <PencilIcon aria-hidden="true" />
                </Button>
                <Button size="sm" variant="ghost" aria-label={`Remove ${nameOf(p)}`} disabled={busy} onClick={() => remove(p)}>
                  <Trash2Icon aria-hidden="true" />
                </Button>
              </li>
            ),
          )}
        </ul>
        {editing && !editing.id ? (
          <ProviderEditor draft={editing} onDone={text => void afterChange(text)} onCancel={() => setEditing(null)} />
        ) : (
          <Button type="button" variant="outline" className="w-fit" disabled={busy} onClick={add}>
            <PlusIcon aria-hidden="true" />
            Add provider
          </Button>
        )}
      </Section>

      <Section title="Default model">
        <select
          aria-label="Default model"
          value={general.defaultModel}
          onChange={e => setGeneral({ ...general, defaultModel: e.target.value })}
          className="h-9 rounded-md border bg-transparent px-3 text-sm shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30"
        >
          {!general.defaultModel && <option value="">Choose a model</option>}
          {s.providers.map(p => (
            <optgroup key={p.id} label={nameOf(p)} className="bg-popover text-popover-foreground">
              {p.models.map(m => (
                <option key={m} value={`${p.id}::${m}`} className="bg-popover text-popover-foreground">
                  {m}
                </option>
              ))}
            </optgroup>
          ))}
        </select>
        <span className="text-xs text-muted-foreground">New sessions start with it. Switch any time from the model menu under the input.</span>
      </Section>

      <Section title="Thinking">
        <select
          aria-label="Thinking"
          value={general.thinkingBudget ?? 0}
          onChange={e => setGeneral({ ...general, thinkingBudget: Number(e.target.value) || null })}
          className="h-9 w-fit rounded-md border bg-transparent px-3 text-sm shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30"
        >
          {[
            [0, 'Off'],
            [4096, 'Light — 4k tokens'],
            [16384, 'Medium — 16k tokens'],
            [32768, 'Deep — 32k tokens'],
          ].map(([value, label]) => (
            <option key={value} value={value} className="bg-popover text-popover-foreground">
              {label}
            </option>
          ))}
          {general.thinkingBudget !== null && ![4096, 16384, 32768].includes(general.thinkingBudget) && (
            <option value={general.thinkingBudget}>{general.thinkingBudget} tokens</option>
          )}
        </select>
        <span className="text-xs text-muted-foreground">
          How much Anthropic-compatible models may think before answering; the thinking shows in the chat. Models that always reason (such as many local ones) show theirs either way.
        </span>
      </Section>

      <Section title="Reply length">
        <select
          aria-label="Reply length"
          value={general.maxTokens}
          onChange={e => setGeneral({ ...general, maxTokens: Number(e.target.value) })}
          className="h-9 w-fit rounded-md border bg-transparent px-3 text-sm shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30"
        >
          {[
            [8192, 'Standard — 8k tokens'],
            [16384, 'Long — 16k tokens'],
            [32768, 'Very long — 32k tokens'],
            [65536, 'Maximum — 64k tokens'],
          ].map(([value, label]) => (
            <option key={value} value={value} className="bg-popover text-popover-foreground">
              {label}
            </option>
          ))}
          {![8192, 16384, 32768, 65536].includes(general.maxTokens) && (
            <option value={general.maxTokens}>{general.maxTokens} tokens</option>
          )}
        </select>
        <span className="text-xs text-muted-foreground">
          The most a model may write in one reply, thinking included. Models that reason before answering (such as Qwen or
          DeepSeek reasoner) often need 32k. The model must allow it: some, such as deepseek-chat, stop at 8k.
        </span>
      </Section>

      <Section title="Steps per message">
        <Input
          type="number"
          min={0}
          aria-label="Steps per message"
          value={general.maxSteps}
          onChange={e => setGeneral({ ...general, maxSteps: Math.max(0, Math.floor(Number(e.target.value) || 0)) })}
          className="w-32"
        />
        <span className="text-xs text-muted-foreground">
          How many model calls one message may take before the agent stops and asks you to continue. 0 is no limit. Default 200.
        </span>
      </Section>

      <Section title="Context window">
        <Input
          type="number"
          min={1000}
          step={1000}
          value={general.contextWindow ?? ''}
          onChange={e => setGeneral({ ...general, contextWindow: e.target.value ? Number(e.target.value) : null })}
          placeholder="200000"
          className="w-40"
          aria-label="Context window"
        />
        <span className="text-xs text-muted-foreground">How many tokens the model can take. ant summarizes the conversation as it gets close. Empty means 200,000.</span>
      </Section>

      <Section title="Attachments the model can read">
        <div className="flex gap-5 text-sm">
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={general.mediaImages} onChange={e => setGeneral({ ...general, mediaImages: e.target.checked })} />
            Images
          </label>
          <label className="flex items-center gap-2">
            <input type="checkbox" checked={general.mediaPdf} onChange={e => setGeneral({ ...general, mediaPdf: e.target.checked })} />
            PDFs
          </label>
        </div>
      </Section>

      <div className="flex flex-wrap items-center gap-2 pt-4">
        <Button type="button" disabled={busy} onClick={saveGeneral}>
          <Spin on={busy} icon={<CheckIcon aria-hidden="true" />} />
          Save
        </Button>
        <span className="ml-auto flex items-center gap-1 text-xs text-muted-foreground" title={s.path}>
          <KeyRound className="size-3.5" aria-hidden="true" />
          Other settings: {s.path}
        </span>
      </div>
      {note && (
        <p role={note.ok ? 'status' : 'alert'} className={`mt-3 text-sm break-words ${note.ok ? 'text-muted-foreground' : 'text-destructive'}`}>
          {note.text}
        </p>
      )}
    </div>
  );
}
