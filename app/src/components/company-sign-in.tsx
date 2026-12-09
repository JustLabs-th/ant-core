import { useEffect, type ReactNode } from 'react';
import { Building2, Loader2, LogOut } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { cancelCompanySignIn, companySignIn, companySignOut, refreshCompany, useCompany, type CompanyProfile } from '@/lib/company';

/**
 * Nothing but the sign-in shows until the person signs in with the company's SSO, and again once their
 * gateway key expires.
 */
export function CompanyGate({ children }: { children: ReactNode }) {
  const { loading, signingIn, device, status, error } = useCompany();

  // The key is short-lived: check again when it expires and when the window comes back.
  useEffect(() => {
    const onFocus = () => void refreshCompany();
    window.addEventListener('focus', onFocus);
    const left = status.expiresAt ? Date.parse(status.expiresAt) - Date.now() : NaN;
    const timer = Number.isFinite(left) && left > 0 ? window.setTimeout(onFocus, Math.min(left + 1000, 2_000_000_000)) : undefined;
    return () => {
      window.removeEventListener('focus', onFocus);
      if (timer) window.clearTimeout(timer);
    };
  }, [status.expiresAt]);

  if (loading) return null;
  if (status.signedIn || status.externalEngine === 'codex') return <>{children}</>;
  return (
    <div className="flex h-svh items-center justify-center bg-background p-6">
      <div className="flex w-full max-w-sm flex-col items-center gap-5 text-center">
        <div className="flex size-12 items-center justify-center rounded-xl bg-muted">
          <Building2 className="size-6" aria-hidden="true" />
        </div>
        <div className="space-y-1.5">
          <h1 className="text-xl font-semibold">Ant Code</h1>
          <p className="text-sm text-muted-foreground">Sign in with your company account to get started.</p>
        </div>
        {status.configError ? (
          <p className="text-sm text-destructive">{status.configError}</p>
        ) : (
          <Button className="w-full" onClick={() => void companySignIn()} disabled={signingIn}>
            {signingIn && <Loader2 className="animate-spin" aria-hidden="true" />}
            {signingIn ? 'Waiting for sign-in in the browser…' : 'Sign in with company SSO'}
          </Button>
        )}
        {device && (
          <div className="w-full space-y-2 rounded-lg border p-4">
            <p className="text-xs text-muted-foreground">Confirm this code on the sign-in page that opened in your browser.</p>
            <p className="font-mono text-2xl font-semibold tracking-widest">{device.userCode}</p>
            <p className="text-xs text-muted-foreground">
              If the browser did not open, go to <span className="select-all font-mono">{device.verificationUri}</span>
            </p>
          </div>
        )}
        {signingIn && (
          <Button variant="ghost" size="sm" onClick={() => void cancelCompanySignIn()}>
            Cancel
          </Button>
        )}
        {error && <p className="text-sm text-destructive">{error}</p>}
      </div>
    </div>
  );
}

function Row({ label, value }: { label: string; value?: string | null }) {
  if (!value) return null;
  return (
    <div className="flex justify-between gap-4 py-1.5 text-sm">
      <span className="text-muted-foreground">{label}</span>
      <span className="truncate text-right">{value}</span>
    </div>
  );
}

/** Settings › Account. */
export function CompanyAccountPanel() {
  const { status } = useCompany();
  if (status.externalEngine === 'codex') {
    return <p className="text-sm text-muted-foreground">This preview uses the account configured in the Codex home.</p>;
  }
  const p: CompanyProfile = status.profile ?? {};
  const expires = status.expiresAt ? new Date(status.expiresAt).toLocaleString() : null;
  return (
    <div className="space-y-4">
      <div className="divide-y rounded-lg border px-4 py-2">
        <Row label="Name" value={p.name} />
        <Row label="Email" value={p.email} />
        <Row label="Username" value={p.username} />
        <Row label="Employee ID" value={p.employeeId} />
        <Row label="Department" value={p.department} />
        <Row label="Title" value={p.title} />
        <Row label="Groups" value={p.groups?.join(', ')} />
        <Row label="Roles" value={p.roles?.join(', ')} />
        {Object.entries(p.other ?? {}).map(([k, v]) => <Row key={k} label={k} value={v} />)}
      </div>
      <div className="divide-y rounded-lg border px-4 py-2">
        <Row label="Models" value={status.models?.join(', ')} />
        <Row label="Default model" value={status.model} />
        <Row label="Gateway" value={status.gateway} />
        <Row label="Sign-in expires" value={expires} />
      </div>
      {status.modelsError && <p className="text-sm text-destructive">{status.modelsError}</p>}
      {status.notice && (
        <p className="whitespace-pre-line rounded-lg border px-4 py-3 text-sm text-muted-foreground">{status.notice}</p>
      )}
      <p className="text-xs text-muted-foreground">The agent sees the details above so it knows who it works for. The sign-in token stays in the Windows credential store and is never given to the agent.</p>
      <Button variant="outline" onClick={() => void companySignOut()}>
        <LogOut aria-hidden="true" />
        Sign out
      </Button>
    </div>
  );
}
