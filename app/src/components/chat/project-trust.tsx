import { ShieldAlertIcon } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from '@/components/ui/item';

export interface ProjectTrust {
  hooks: { when: string; matcher: string; command: string }[];
  hooksTrusted: boolean;
  mcp: { name: string; command: string }[];
  mcpTrusted: boolean;
}

/** Whether the project has hooks or MCP servers that were never approved. */
export const needsTrust = (t: ProjectTrust | null) => !!t && ((!t.hooksTrusted && t.hooks.length > 0) || (!t.mcpTrusted && t.mcp.length > 0));

/**
 * A project's own hooks and MCP servers run commands chosen by whoever wrote the repository, so they stay off
 * until the user has seen them and said yes. The answer is shared with the CLI and asked again if they change.
 */
export function ProjectTrustCard({ trust, onAllow, onDismiss, busy }: { trust: ProjectTrust; onAllow: () => void; onDismiss: () => void; busy?: boolean }) {
  const hooks = trust.hooksTrusted ? [] : trust.hooks;
  const mcp = trust.mcpTrusted ? [] : trust.mcp;
  return (
    <Item size="sm" variant="outline" className="relative mb-5 bg-background shadow-sm" role="region" aria-label="Project settings to approve">
      <ItemMedia variant="icon">
        <ShieldAlertIcon aria-hidden="true" />
      </ItemMedia>
      <ItemContent>
        <ItemTitle>This project wants to run its own {[hooks.length && 'hooks', mcp.length && 'MCP servers'].filter(Boolean).join(' and ')}</ItemTitle>
        <ItemDescription>
          They come from the project's .ant/settings.json and run commands on your computer. Allow them only if you trust this project. They stay off until you do.
        </ItemDescription>
        <div className="mt-2 flex flex-col gap-1 text-xs">
          {hooks.map((h, i) => (
            <div key={`h${i}`} className="min-w-0">
              <span className="text-muted-foreground">
                Hook, {h.when} {h.matcher}:
              </span>{' '}
              <code className="break-all font-mono">{h.command}</code>
            </div>
          ))}
          {mcp.map(m => (
            <div key={m.name} className="min-w-0">
              <span className="text-muted-foreground">MCP server {m.name}:</span> <code className="break-all font-mono">{m.command}</code>
            </div>
          ))}
        </div>
        <p className="mt-2 text-xs text-muted-foreground">Sessions started after you allow them use them. If they change, you are asked again.</p>
      </ItemContent>
      <ItemActions>
        <Button size="sm" variant="outline" onClick={onDismiss} disabled={busy}>
          Not now
        </Button>
        <Button size="sm" onClick={onAllow} disabled={busy}>
          Allow
        </Button>
      </ItemActions>
    </Item>
  );
}
