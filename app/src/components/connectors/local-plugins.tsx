import { useEffect, useState, useRef } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogTitle } from '@/components/ui/dialog';
import { useCodex } from '@/lib/codex';

interface Plugin {
  id: string;
  name: string;
  installed: boolean;
  enabled: boolean;
  installPolicy: string;
  availability?: string;
  authPolicy: string;
  mustShowInstallationInterstitial?: boolean | null;
}

interface Marketplace {
  name: string;
  path?: string | null;
  interface?: { displayName?: string | null } | null;
  plugins: Plugin[];
}

type PluginAction = { plugin: Plugin; marketplacePath?: string };

function actionFor(marketplace: Marketplace, plugin: Plugin): PluginAction | undefined {
  if (plugin.installed) return { plugin };
  if (!marketplace.path || plugin.installPolicy !== 'AVAILABLE' || plugin.availability === 'DISABLED_BY_ADMIN'
    || plugin.authPolicy !== 'ON_USE' || plugin.mustShowInstallationInterstitial) return;
  return { plugin, marketplacePath: marketplace.path };
}

interface PluginCatalog {
  marketplaces: Marketplace[];
  marketplaceLoadErrors?: unknown[];
}

export function LocalPlugins({ cwd, query }: { cwd?: string; query: string }) {
  const engine = useCodex();
  if (engine.status !== 'ready') return <p className="text-sm text-muted-foreground">Connect Codex to see plugins.</p>;
  if (engine.info?.company !== false) return <p className="text-sm text-muted-foreground">Plugins are available in Local mode.</p>;
  return <PluginCatalogPanel key={JSON.stringify([engine.info.connectionId, cwd])} cwd={cwd} query={query} />;
}

function PluginCatalogPanel({ cwd, query }: { cwd?: string; query: string }) {
  const [catalog, setCatalog] = useState<PluginCatalog>();
  const [error, setError] = useState('');
  const [pending, setPending] = useState<PluginAction>();
  const [busy, setBusy] = useState(false);
  const actionLock = useRef(false);
  const [actionError, setActionError] = useState('');
  const [notice, setNotice] = useState('');
  const [revision, setRevision] = useState(0);

  useEffect(() => {
    let current = true;
    invoke<PluginCatalog>('codex_request', {
      method: 'plugin/list',
      params: cwd ? { cwds: [cwd] } : {},
    }).then(
      result => { if (current) setCatalog(result); },
      cause => { if (current) setError(String(cause)); },
    );
    return () => { current = false; };
  }, [cwd, revision]);

  function reload() {
    setCatalog(undefined);
    setError('');
    setRevision(value => value + 1);
  }

  async function applyAction() {
    if (!pending || actionLock.current) return;
    actionLock.current = true;
    setBusy(true);
    setActionError('');
    setNotice('');
    try {
      if (pending.marketplacePath) {
        const result = await invoke<{ appsNeedingAuth?: unknown[] }>('codex_request', {
          method: 'plugin/install',
          params: { marketplacePath: pending.marketplacePath, pluginName: pending.plugin.name },
        });
        if (result.appsNeedingAuth?.length) {
          setNotice('Plugin installed. Connect its required apps before use.');
        }
      } else {
        await invoke('codex_request', {
          method: 'plugin/uninstall',
          params: { pluginId: pending.plugin.id },
        });
      }
      setPending(undefined);
      reload();
    } catch (error) {
      setActionError(String(error));
    } finally {
      actionLock.current = false;
      setBusy(false);
    }
  }

  const needle = query.trim().toLowerCase();
  const marketplaces = catalog?.marketplaces.map(marketplace => ({
    ...marketplace,
    plugins: marketplace.plugins.filter(plugin => plugin.name.toLowerCase().includes(needle)),
  })).filter(marketplace => marketplace.plugins.length > 0);

  return (
    <section aria-label="Plugins" className="space-y-4">
      <button type="button" onClick={reload} disabled={!catalog && !error}
        className="rounded-md border px-2 py-1 text-xs hover:bg-muted disabled:opacity-50">
        Refresh
      </button>
      {notice && <p role="status" className="text-xs">{notice}</p>}
      {error && <p role="alert" className="break-words text-xs text-destructive">{error}</p>}
      {!catalog && !error && <p role="status" className="text-xs text-muted-foreground">Loading plugins…</p>}
      {catalog?.marketplaceLoadErrors?.length ? (
        <p role="status" className="text-xs text-muted-foreground">Some marketplaces could not be loaded.</p>
      ) : null}
      {catalog && !marketplaces?.length && (
        <p className="text-xs text-muted-foreground">{needle ? 'No matching plugins.' : 'No plugins found.'}</p>
      )}
      {marketplaces?.map(marketplace => (
        <div key={marketplace.name}>
          <h4 className="mb-2 text-sm font-medium text-muted-foreground">{marketplace.interface?.displayName || marketplace.name}</h4>
          <ul className="grid grid-cols-1 gap-3 md:grid-cols-2">
            {marketplace.plugins.map(plugin => {
              const action = actionFor(marketplace, plugin);
              return (
                <li key={plugin.id} className="flex min-w-0 items-center justify-between gap-3 rounded-xl border bg-card p-4 text-sm">
                  <span className="min-w-0 break-words font-medium">{plugin.name}</span>
                  <div className="flex shrink-0 flex-col items-end gap-2 text-xs">
                    <span className="text-muted-foreground">
                      {plugin.installed ? (plugin.enabled ? 'Enabled' : 'Disabled') : 'Not installed'}
                    </span>
                    {action && (
                      <Button size="sm" variant="outline" onClick={() => { setActionError(''); setPending(action); }}>
                        {plugin.installed ? 'Uninstall' : 'Install'}
                      </Button>
                    )}
                  </div>
                </li>
              );
            })}
          </ul>
        </div>
      ))}
      {pending && (
        <Dialog open onOpenChange={open => { if (!open && !busy) setPending(undefined); }}>
          <DialogContent>
            <DialogTitle>{pending.plugin.installed ? 'Uninstall' : 'Install'} {pending.plugin.name}?</DialogTitle>
            <DialogDescription>
              {pending.plugin.installed
                ? 'Remove this plugin from your local Codex setup.'
                : 'Only install plugins you trust. Plugins can provide skills and tools to Codex.'}
            </DialogDescription>
            {actionError && <p role="alert" className="break-words text-sm text-destructive">{actionError}</p>}
            <DialogFooter>
              <Button variant="outline" disabled={busy} onClick={() => setPending(undefined)}>Cancel</Button>
              <Button disabled={busy} onClick={() => void applyAction()}>
                {busy ? 'Working…' : pending.plugin.installed ? 'Uninstall plugin' : 'Install plugin'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </section>
  );
}
