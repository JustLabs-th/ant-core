import { useEffect, useState } from 'react';
import { CheckIcon, KeyRound, ListRestart, LoaderCircle, Plug } from 'lucide-react';
import { invoke, isTauri } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';

interface ModelSettings {
  provider: 'anthropic' | 'openai';
  baseUrl: string;
  model: string;
  contextWindow: number | null;
  mediaImages: boolean;
  mediaPdf: boolean;
  keySource: 'keychain' | 'file' | 'environment' | 'none';
  path: string;
}
type Form = Omit<ModelSettings, 'keySource' | 'path'>;

const KEY_SOURCE: Record<ModelSettings['keySource'], string> = {
  keychain: 'Saved in the system credential store.',
  file: 'Stored as plain text in settings.json. Save it here to move it to the credential store.',
  environment: 'Taken from ANTHROPIC_API_KEY in the environment.',
  none: 'No key yet.',
};

interface Preset {
  id: string;
  label: string;
  provider: 'anthropic' | 'openai';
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
  { id: 'ollama', label: 'Ollama', provider: 'openai', baseUrl: 'http://localhost:11434/v1', keyless: true, models: [], hint: 'Runs on this computer at localhost:11434. No key needed.' },
  { id: 'lmstudio', label: 'LM Studio', provider: 'openai', baseUrl: 'http://localhost:1234/v1', keyless: true, models: [], hint: 'Runs on this computer at localhost:1234. No key needed.' },
  { id: 'custom-openai', label: 'Custom (OpenAI-compatible)', provider: 'openai', baseUrl: null, models: [], hint: 'vLLM, gateways and other servers that speak the OpenAI API.' },
  { id: 'custom-anthropic', label: 'Custom (Anthropic-compatible)', provider: 'anthropic', baseUrl: null, models: [], hint: 'Servers that speak the Anthropic Messages API.' },
];

const norm = (url: string) => url.trim().replace(/\/+$/, '');

/** The preset these settings match; anything else is Custom. */
function presetFor(provider: Form['provider'], baseUrl: string): Preset {
  return (
    PRESETS.find(p => p.provider === provider && p.baseUrl !== null && norm(p.baseUrl) === norm(baseUrl)) ??
    PRESETS.find(p => p.provider === provider && p.baseUrl === null)!
  );
}

function Field({ label, hint, children }: { label: string; hint?: string; children: React.ReactNode }) {
  return (
    <label className="flex flex-col gap-1.5 border-b py-4 last:border-b-0">
      <span className="text-sm font-medium">{label}</span>
      {children}
      {hint && <span className="text-xs text-muted-foreground">{hint}</span>}
    </label>
  );
}

/** Provider, endpoint, model and API key: what ant needs to talk to a model. */
export function ModelSettingsPanel({ onSaved }: { onSaved?: () => void }) {
  const [loaded, setLoaded] = useState<ModelSettings | null>(null);
  const [form, setForm] = useState<Form | null>(null);
  const [key, setKey] = useState('');
  const [busy, setBusy] = useState<'save' | 'test' | 'remove' | null>(null);
  const [note, setNote] = useState<{ ok: boolean; text: string } | null>(null);
  const [presetId, setPresetId] = useState<string>('anthropic');
  const [models, setModels] = useState<string[]>([]);
  const [loadingModels, setLoadingModels] = useState(false);

  async function load() {
    const s = await invoke<ModelSettings>('settings_get');
    setLoaded(s);
    setForm({ provider: s.provider, baseUrl: s.baseUrl, model: s.model, contextWindow: s.contextWindow, mediaImages: s.mediaImages, mediaPdf: s.mediaPdf });
    setPresetId(presetFor(s.provider, s.baseUrl).id);
  }
  useEffect(() => {
    if (isTauri()) void load().catch(error => setNote({ ok: false, text: String(error) }));
  }, []);

  if (!isTauri()) return <p className="text-sm text-muted-foreground">Open the Ant Code app to change these settings.</p>;
  if (!form || !loaded) return <p className="text-sm text-muted-foreground">{note?.text ?? 'Loading…'}</p>;

  const set = (change: Partial<Form>) => {
    setForm({ ...form, ...change });
    setNote(null);
  };
  const preset = PRESETS.find(p => p.id === presetId) ?? PRESETS[0];
  const custom = preset.baseUrl === null;
  const choosePreset = (id: string) => {
    const next = PRESETS.find(p => p.id === id)!;
    setPresetId(id);
    setModels([]);
    // Switching to Custom keeps the URL so it can be edited; presets set theirs.
    set({ provider: next.provider, baseUrl: next.baseUrl ?? (custom ? form.baseUrl : '') });
  };
  const loadModels = async () => {
    setLoadingModels(true);
    setNote(null);
    try {
      const ids = await invoke<string[]>('models_list', { provider: form.provider, baseUrl: form.baseUrl, key: key || null });
      setModels(ids);
      setNote({ ok: true, text: ids.length ? `Found ${ids.length} models.` : 'The provider listed no models. Type the model id instead.' });
    } catch (error) {
      setNote({ ok: false, text: String(error) });
    } finally {
      setLoadingModels(false);
    }
  };
  const suggestions = [...new Set([...models, ...preset.models])];

  async function run(kind: 'save' | 'test' | 'remove', action: () => Promise<string>) {
    setBusy(kind);
    setNote(null);
    try {
      setNote({ ok: true, text: await action() });
    } catch (error) {
      setNote({ ok: false, text: String(error) });
    } finally {
      setBusy(null);
    }
  }

  const test = () =>
    run('test', async () => `Connected. The model replied: ${await invoke<string>('settings_test', { input: form, key: key || null })}`);
  const save = () =>
    run('save', async () => {
      await invoke('settings_put', { input: form });
      if (key.trim()) await invoke('api_key_save', { key });
      setKey('');
      await load();
      onSaved?.();
      return 'Saved. New sessions use these settings.';
    });
  const removeKey = () =>
    run('remove', async () => {
      await invoke('api_key_remove');
      await load();
      onSaved?.();
      return 'Key removed from the credential store.';
    });

  return (
    <form
      onSubmit={event => {
        event.preventDefault();
        void save();
      }}
    >
      <Field label="Provider" hint={preset.hint}>
        <select
          aria-label="Provider"
          value={presetId}
          onChange={e => choosePreset(e.target.value)}
          className="h-9 w-full rounded-md border bg-transparent px-3 text-sm shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30"
        >
          {PRESETS.map(p => (
            <option key={p.id} value={p.id} className="bg-popover text-popover-foreground">
              {p.label}
            </option>
          ))}
        </select>
      </Field>

      {custom && (
        <Field label="Server URL" hint={form.provider === 'openai' ? 'The API root up to the version, e.g. https://gateway.example.com/v1' : 'The API root, e.g. https://example.com/anthropic'}>
          <Input value={form.baseUrl} onChange={e => set({ baseUrl: e.target.value })} placeholder="https://" spellCheck={false} aria-label="Server URL" />
        </Field>
      )}

      <Field label="Model" hint="Pick one from the list, or type the id the provider expects.">
        <div className="flex gap-2">
          <Input
            value={form.model}
            onChange={e => set({ model: e.target.value })}
            placeholder={preset.models[0] ?? (preset.keyless ? 'llama3.1:8b' : 'model id')}
            spellCheck={false}
            list="model-suggestions"
            aria-label="Model"
          />
          <datalist id="model-suggestions">
            {suggestions.map(m => (
              <option key={m} value={m} />
            ))}
          </datalist>
          <Button type="button" variant="outline" disabled={loadingModels || busy !== null} onClick={() => void loadModels()}>
            {loadingModels ? <LoaderCircle className="animate-spin" aria-hidden="true" /> : <ListRestart aria-hidden="true" />}
            Load models
          </Button>
        </div>
      </Field>

      <Field label="API key" hint={preset.keyless && loaded.keySource === 'none' ? 'Not needed for a local server.' : KEY_SOURCE[loaded.keySource]}>
        <div className="flex gap-2">
          <Input
            type="password"
            value={key}
            onChange={e => setKey(e.target.value)}
            placeholder={loaded.keySource === 'none' ? 'Paste your key' : 'Paste a new key to replace it'}
            autoComplete="off"
            spellCheck={false}
            aria-label="API key"
          />
          {loaded.keySource === 'keychain' && (
            <Button type="button" variant="outline" disabled={busy !== null} onClick={() => void removeKey()}>
              Remove
            </Button>
          )}
        </div>
      </Field>

      <Field label="Context window" hint="How many tokens the model can take. ant summarizes the conversation as it gets close. Empty means 200,000.">
        <Input
          type="number"
          min={1000}
          step={1000}
          value={form.contextWindow ?? ''}
          onChange={e => set({ contextWindow: e.target.value ? Number(e.target.value) : null })}
          placeholder="200000"
          className="w-40"
        />
      </Field>

      <Field label="Attachments the model can read">
        <div className="flex gap-5 text-sm">
          <span className="flex items-center gap-2">
            <input type="checkbox" checked={form.mediaImages} onChange={e => set({ mediaImages: e.target.checked })} />
            Images
          </span>
          <span className="flex items-center gap-2">
            <input type="checkbox" checked={form.mediaPdf} onChange={e => set({ mediaPdf: e.target.checked })} />
            PDFs
          </span>
        </div>
      </Field>

      <div className="flex flex-wrap items-center gap-2 pt-4">
        <Button type="submit" disabled={busy !== null}>
          {busy === 'save' ? <LoaderCircle className="animate-spin" aria-hidden="true" /> : <CheckIcon aria-hidden="true" />}
          Save
        </Button>
        <Button type="button" variant="outline" disabled={busy !== null} onClick={() => void test()}>
          {busy === 'test' ? <LoaderCircle className="animate-spin" aria-hidden="true" /> : <Plug aria-hidden="true" />}
          Test connection
        </Button>
        <span className="ml-auto flex items-center gap-1 text-xs text-muted-foreground" title={loaded.path}>
          <KeyRound className="size-3.5" aria-hidden="true" />
          Other settings: {loaded.path}
        </span>
      </div>
      {note && (
        <p role={note.ok ? 'status' : 'alert'} className={`mt-3 text-sm break-words ${note.ok ? 'text-muted-foreground' : 'text-destructive'}`}>
          {note.text}
        </p>
      )}
    </form>
  );
}
