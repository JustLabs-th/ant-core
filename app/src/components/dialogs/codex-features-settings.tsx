import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Badge } from '@/components/ui/badge';
import { useCodex } from '@/lib/codex';

const features = [
  { name: 'multi_agent_v2', label: 'Multi-agent v2' },
  { name: 'memories', label: 'Memories', description: 'Allow Codex to save and reuse context across local sessions.' },
  { name: 'code_mode', label: 'Code Mode' },
];

interface Feature {
  name: string;
  enabled: boolean;
  stage: string;
}

async function listFeatures() {
  const features: Feature[] = [];
  let cursor: string | null = null;
  do {
    const page: { data: Feature[]; nextCursor: string | null } = await invoke('codex_request', {
      method: 'experimentalFeature/list',
      params: { cursor, limit: 100 },
    });
    features.push(...page.data);
    cursor = page.nextCursor;
  } while (cursor);
  return features;
}

export function CodexFeaturesSettings() {
  const engine = useCodex();
  if (engine.status !== 'ready') return <p className="text-sm text-muted-foreground">Connect Codex to see its features.</p>;
  if (engine.info?.company !== false) return <p className="text-sm text-muted-foreground">Feature status is available in Local mode.</p>;
  return <FeatureList key={engine.info.connectionId} />;
}

function FeatureList() {
  const [loaded, setLoaded] = useState<Feature[]>();
  const [error, setError] = useState('');
  const [saving, setSaving] = useState<string>();

  useEffect(() => {
    let current = true;
    listFeatures().then(
      list => { if (current) setLoaded(list); },
      cause => { if (current) setError(String(cause)); },
    );
    return () => { current = false; };
  }, []);

  async function setEnabled(feature: Feature, enabled: boolean) {
    setSaving(feature.name);
    setError('');
    try {
      const result = await invoke<{ overriddenMetadata?: { message?: string } }>('codex_request', {
        method: 'config/batchWrite',
        params: {
          edits: [{ keyPath: 'features.' + feature.name, value: enabled, mergeStrategy: 'upsert' }],
          reloadUserConfig: true,
        },
      });
      const next = await listFeatures();
      setLoaded(next);
      if (next.find(item => item.name === feature.name)?.enabled !== enabled) {
        setError(result.overriddenMetadata?.message || 'Codex still reports a different setting.');
      }
    } catch (cause) {
      setError(String(cause));
    } finally {
      setSaving(undefined);
    }
  }

  if (!loaded && error) return <p role="alert" className="break-words text-sm text-destructive">{error}</p>;
  if (!loaded) return <p role="status" className="text-sm text-muted-foreground">Loading Codex features…</p>;

  return (
    <div>
      {error && <p role="alert" className="break-words text-sm text-destructive">{error}</p>}
      <ul className="divide-y">
      {features.map(({ name, label, description }) => {
        const feature = loaded.find(item => item.name === name);
        return (
          <li key={name} className="flex items-center justify-between gap-3 py-3 text-sm">
            <div>
              <span className="font-medium">{label}</span>
              {description && <p className="text-xs text-muted-foreground">{description}</p>}
            </div>
            <div className="flex items-center gap-2">
              {feature?.stage === 'underDevelopment' && <span className="text-muted-foreground">Under development</span>}
              {feature?.stage === 'stable' && name !== 'code_mode' ? (
                <input
                  type="checkbox"
                  role="switch"
                  aria-label={label}
                  checked={feature.enabled}
                  disabled={!!saving}
                  onChange={event => void setEnabled(feature, event.target.checked)}
                  className="size-4 accent-primary"
                />
              ) : (
                <Badge variant="secondary">{feature ? (feature.enabled ? 'Enabled' : 'Disabled') : 'Unavailable'}</Badge>
              )}
            </div>
          </li>
        );
      })}
      </ul>
    </div>
  );
}
