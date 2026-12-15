import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { Building2, Plug, RefreshCw, Search, Server } from 'lucide-react';
import { BrandIcon, LogoImage, brandFor } from '@/components/connectors/brand-icon';
import { LocalPlugins } from '@/components/connectors/local-plugins';
import { Badge } from '@/components/ui/badge';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { codex, type Connector, type McpServer } from '@/lib/codex';
import { ScrollArea } from '@/components/ui/scroll-area';
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription, DialogFooter } from '@/components/ui/dialog';
import { matchesQuery, mcpMatches, type McpFilter } from '@/lib/integration-ux';
import {
  companyConnectors,
  connectCompanyConnector,
  disconnectCompanyConnector,
  useCompany,
  type CompanyConnector,
} from '@/lib/company';

const statusLabels: Record<string, string> = {
  connected: 'Connected',
  starting: 'Starting',
  notStarted: 'Not started',
  authenticationRequired: 'Sign-in required',
  failed: 'Failed',
  cancelled: 'Cancelled',
  disabled: 'Disabled',
};

type Tab = 'yours' | 'plugins';

/** One connector as a card: icon tile, name, description, who provides it, and what can be done. */
function Card({
  icon,
  name,
  description,
  by,
  action,
  note,
}: {
  icon: ReactNode;
  name: string;
  description: string;
  by: string;
  action: ReactNode;
  note?: string;
}) {
  return (
    <li className="flex items-start gap-4 rounded-xl border p-4">
      <div className="flex size-12 shrink-0 items-center justify-center rounded-lg border bg-muted/40 text-muted-foreground">
        {icon}
      </div>
      <div className="min-w-0 flex-1">
        <h3 className="truncate text-sm font-semibold">{name}</h3>
        <p className="mt-0.5 line-clamp-2 text-sm text-muted-foreground">{description}</p>
        <p className="mt-1 truncate text-xs text-muted-foreground">by {by}</p>
        {note && <p className="mt-1 text-xs text-destructive">{note}</p>}
      </div>
      <div className="shrink-0">{action}</div>
    </li>
  );
}

function Section({ title, count, children }: { title: string; count: number; children: ReactNode }) {
  return (
    <section className="space-y-3">
      <h2 className="flex items-center gap-2 text-sm font-semibold">
        {title}
        <span className="rounded-md bg-muted px-1.5 py-0.5 text-xs font-normal text-muted-foreground">{count}</span>
      </h2>
      <ul className="grid gap-3 md:grid-cols-2">{children}</ul>
    </section>
  );
}

/** What ant is connected to: MCP servers from settings.json. */
export function ConnectorsPage({ engineReady, cwd }: { engineReady: boolean; cwd?: string }) {
  const [tab, setTab] = useState<Tab>('yours');
  const [query, setQuery] = useState('');
  const [servers, setServers] = useState<McpServer[]>([]);
  const [apps, setApps] = useState<Connector[]>([]);
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const operation = useRef(false);
  const [filter, setFilter] = useState<McpFilter>('all');
  const [checkedAt, setCheckedAt] = useState<number | null>(null);
  const [appError, setAppError] = useState('');
  const [disconnectName, setDisconnectName] = useState<string | null>(null);
  const company = useCompany();
  const companyOn = !!company.status.signedIn;
  const [companyList, setCompanyList] = useState<CompanyConnector[]>([]);
  const [companyError, setCompanyError] = useState('');
  /** Connectors whose sign-in page was opened; the tools appear after a reload. */
  const [opened, setOpened] = useState<string[]>([]);

  const loadCompany = useCallback(async () => {
    if (!companyOn) { setCompanyList([]); setCompanyError(''); return; }
    try {
      setCompanyList(await companyConnectors());
      setCompanyError('');
    } catch (reason) {
      setCompanyError(String(reason));
    }
  }, [companyOn]);

  const loadEngine = useCallback(
    async (reload: boolean) => {
      if (operation.current) return;
      operation.current = true;
      setBusy(true);
      setError('');
      setAppError('');
      try {
        if (reload) await codex.reloadMcp();
        setServers(await codex.mcpServers());
        setCheckedAt(Date.now());
        try { setApps(await codex.connectors()); }
        catch (reason) { setAppError(String(reason)); }
        await loadCompany();
        if (reload) setOpened([]);
      } catch (reason) {
        setError(String(reason));
      } finally {
        operation.current = false;
        setBusy(false);
      }
    },
    [loadCompany],
  );

  const connect = async (name: string) => {
    if (!companyOn || operation.current) return;
    operation.current = true;
    setBusy(true);
    setCompanyError('');
    try {
      await connectCompanyConnector(name);
      setOpened(list => [...new Set([...list, name])]);
    } catch (reason) {
      setCompanyError(String(reason));
    } finally {
      operation.current = false;
      setBusy(false);
    }
  };
  const disconnect = async (name: string) => {
    if (!companyOn || operation.current) return;
    operation.current = true;
    setBusy(true);
    setCompanyError('');
    try {
      await disconnectCompanyConnector(name);
      setDisconnectName(null);
      await loadCompany();
      if (!engineReady) return;
      await codex.reloadMcp();
      setServers(await codex.mcpServers());
      await loadCompany();
    } catch (reason) {
      setCompanyError(String(reason));
    } finally {
      operation.current = false;
      setBusy(false);
    }
  };

  useEffect(() => {
    if (engineReady) void loadEngine(false);
    else void loadCompany();
  }, [engineReady, loadEngine, loadCompany]);

  // While a sign-in page is open in the browser, watch for the connection to land; then connect the
  // MCP servers again so the connector's own tools replace its connect tool. Coming back to the
  // window checks at once. Gives up after five minutes (the sign-in link has expired by then).
  useEffect(() => {
    if (!companyOn || !engineReady || opened.length === 0) return;
    let stopped = false;
    const until = Date.now() + 5 * 60_000;
    const check = async () => {
      if (stopped || operation.current) return;
      if (Date.now() > until) {
        setOpened([]);
        return;
      }
      try {
        const list = await companyConnectors();
        if (stopped) return;
        setCompanyList(list);
        if (list.some(c => opened.includes(c.name) && c.connected)) {
          stopped = true;
          await loadEngine(true);
        }
      } catch {
        // Keep waiting; the reload button still works.
      }
    };
    const timer = window.setInterval(() => void check(), 3000);
    const onFocus = () => void check();
    window.addEventListener('focus', onFocus);
    return () => {
      stopped = true;
      window.clearInterval(timer);
      window.removeEventListener('focus', onFocus);
    };
  }, [companyOn, engineReady, opened, loadEngine]);

  const needle = query.trim().toLowerCase();
  const yoursServers = useMemo(
    () =>
      servers.filter(server => matchesQuery(needle, server.name, server.origin, server.auth, statusLabels[server.status]) && mcpMatches(server.status, filter)),
    [servers, needle, filter],
  );
  const yoursApps = useMemo(
    () => apps.filter(app => !needle || [app.name, app.description].some(part => part?.toLowerCase().includes(needle))),
    [apps, needle],
  );

  const visibleCompany = companyList.filter(item => matchesQuery(needle, item.name, item.account, item.auth));
  const connected = servers.filter(server => server.status === 'connected').length;
  return (
    <ScrollArea className="flex-1">
      <div className="mx-auto w-full max-w-4xl space-y-6 p-6 lg:p-10">
        <header className="space-y-5">
          <div>
            <div className="mb-2 flex items-center gap-2 text-muted-foreground">
              <Plug className="size-5" aria-hidden="true" />
              <span className="text-xs">INTEGRATIONS</span>
            </div>
            <h1 id="page-title" className="text-2xl font-semibold tracking-tight">
              Connectors
            </h1>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div role="tablist" aria-label="Connectors" className="flex gap-1 rounded-lg bg-muted p-0.5">
              {(['yours', 'plugins'] as const).map(id => (
                <Button
                  key={id}
                  role="tab"
                  aria-selected={tab === id}
                  variant={tab === id ? 'outline' : 'ghost'}
                  size="sm"
                  onClick={() => setTab(id)}
                >
                  {id === 'yours' ? 'Yours' : 'Plugins'}
                </Button>
              ))}
            </div>
            <div className="flex items-center gap-2">
              <div className="relative">
                <Search
                  className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground"
                  aria-hidden="true"
                />
                <Input
                  value={query}
                  onChange={event => setQuery(event.target.value)}
                  placeholder="Search"
                  aria-label={tab === 'plugins' ? 'Search plugins' : 'Search connectors'}
                  className="w-56 pl-8"
                />
              </div>
              <Button hidden={tab === 'plugins'} variant="outline" size="sm" disabled={!engineReady || busy} onClick={() => void loadEngine(true)}>
                <RefreshCw aria-hidden="true" />
                Reload MCP
              </Button>
              <Button hidden={tab === 'plugins'} variant="outline" size="sm" disabled={!engineReady || busy} onClick={() => void loadEngine(false)}>Check status</Button>
            </div>
          </div>
        </header>

        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}

        {tab === 'yours' ? (
          <>
            <div className="flex flex-wrap items-center gap-3 rounded-lg border px-3 py-2 text-xs text-muted-foreground"><span>{connected}/{servers.length} MCP servers connected</span><span>{!engineReady ? 'Engine disconnected · last known status' : busy ? 'Checking…' : checkedAt ? `Checked ${new Date(checkedAt).toLocaleTimeString()}` : 'Not checked yet'}</span></div>
            {appError && <p role="alert" className="text-xs text-destructive">App discovery failed: {appError}</p>}
            {companyOn && (
              <Section title="Company connectors" count={visibleCompany.length}>
                {visibleCompany.map(c => (
                  <Card
                    key={c.name}
                    icon={
                      <BrandIcon brand={brandFor(c.name)} fallback={<Building2 className="size-6" aria-hidden="true" />} />
                    }
                    name={c.name}
                    description={
                      c.auth === 'shared'
                        ? 'Uses the company account'
                        : c.connected
                          ? `Connected as ${c.account || 'you'}`
                          : opened.includes(c.name)
                            ? 'After allowing access in the browser, press Reload and start a new chat'
                            : 'Connect your own account to use its tools'
                    }
                    by="company gateway"
                    action={
                      c.auth === 'shared' ? (
                        <Badge variant="secondary">Shared account</Badge>
                      ) : c.connected ? (
                        <Button variant="outline" size="sm" disabled={busy} onClick={() => setDisconnectName(c.name)}>
                          Disconnect
                        </Button>
                      ) : (
                        <Button size="sm" disabled={busy} onClick={() => void connect(c.name)}>
                          Connect
                        </Button>
                      )
                    }
                  />
                ))}
              </Section>
            )}
            {companyOn && companyError && (
              <p role="alert" className="text-sm text-destructive">
                {companyError}
              </p>
            )}
            {companyOn && !companyError && companyList.length === 0 && (
              <p className="text-sm text-muted-foreground">
                The company has not given your account any connectors yet.
              </p>
            )}
            <div role="group" aria-label="MCP status filter" className="flex flex-wrap gap-1">{(['all', 'connected', 'attention', 'inactive'] as const).map(value => <button key={value} type="button" aria-pressed={filter === value} onClick={() => setFilter(value)} className={`rounded-md border px-2 py-1 text-xs capitalize ${filter === value ? 'bg-muted font-medium' : ''}`}>{value}</button>)}</div>
            <Section title="MCP servers" count={yoursServers.length}>
              {yoursServers.map(server => (
                <Card
                  key={server.name}
                  icon={
                    <BrandIcon
                      brand={brandFor(server.name)}
                      fallback={<Server className="size-6" aria-hidden="true" />}
                    />
                  }
                  name={server.name}
                  description={[server.origin, `${server.toolCount} tools`, `Auth: ${server.auth}`].filter(Boolean).join(' · ')}
                  by="MCP"
                  note={server.error}
                  action={
                    <Badge variant={server.status === 'failed' ? 'destructive' : 'secondary'}>
                      {statusLabels[server.status] ?? server.status}
                    </Badge>
                  }
                />
              ))}
            </Section>
            {!engineReady ? (
              <p className="text-sm text-muted-foreground">Connect ant to see MCP servers and connectors.</p>
            ) : (
              yoursServers.length === 0 && (
                <p className="text-sm text-muted-foreground">
                  {servers.length ? 'No servers match the search or status filter.' : busy ? 'Checking MCP servers…' : 'No MCP servers reported. Reload after updating permitted configuration.'}
                </p>
              )
            )}
            {yoursApps.length > 0 && (
              <Section title="Apps" count={yoursApps.length}>
                {yoursApps.map(app => (
                  <Card
                    key={app.id}
                    icon={
                      <LogoImage
                        url={app.logoUrl}
                        name={app.name}
                        fallback={
                          <BrandIcon
                            brand={brandFor(app.name)}
                            fallback={<Plug className="size-6" aria-hidden="true" />}
                          />
                        }
                      />
                    }
                    name={app.name}
                    description={app.description ?? ''}
                    by="ant"
                    action={
                      <Badge variant="secondary">
                        {!app.enabled ? 'Disabled' : app.connected ? 'Connected' : 'Not connected'}
                      </Badge>
                    }
                  />
                ))}
              </Section>
            )}
          </>
        ) : (
          <LocalPlugins cwd={cwd} query={query} />
        )}
        {disconnectName && <Dialog open onOpenChange={open => { if (!open && !busy) setDisconnectName(null); }}><DialogContent><DialogHeader><DialogTitle>Disconnect {disconnectName}?</DialogTitle><DialogDescription>Your personal connector account will be disconnected from the company gateway. You can reconnect it later.</DialogDescription></DialogHeader><DialogFooter><Button variant="outline" disabled={busy} onClick={() => setDisconnectName(null)}>Cancel</Button><Button variant="destructive" disabled={busy || !companyOn} onClick={() => void disconnect(disconnectName)}>Disconnect</Button></DialogFooter></DialogContent></Dialog>}
      </div>
    </ScrollArea>
  );
}
