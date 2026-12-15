import { useEffect, useState } from 'react';
import { Bell, Copy } from 'lucide-react';
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription, DialogFooter } from '@/components/ui/dialog';
import { Button } from '@/components/ui/button';
import { clearNotifications, markNotificationsRead, useNotifications } from '@/lib/notifications';
import { diagnosticSummary, errorMessage } from '@/lib/error-state';
import { copyText } from '@/lib/clipboard';
export function NotificationCenter({open,onOpenChange}:{open:boolean;onOpenChange:(open:boolean)=>void}) {
  const entries=useNotifications();
  const [copied,setCopied]=useState(false);
  useEffect(()=>{if(open) markNotificationsRead();},[open,entries]);
  return <Dialog open={open} onOpenChange={next=>{setCopied(false);onOpenChange(next);}}>
    <DialogContent className="max-h-[80svh] max-w-xl overflow-hidden">
      <DialogHeader className="pr-12"><DialogTitle className="flex items-center gap-2"><Bell className="size-4" aria-hidden="true" />Notifications</DialogTitle><DialogDescription>Recent error categories for this app session. No raw messages are stored here.</DialogDescription></DialogHeader>
      <div className="max-h-[45svh] min-h-0 space-y-2 overflow-auto px-4">
        {!entries.length&&<p className="py-4 text-sm text-muted-foreground">No notifications</p>}
        {entries.map(item=><div key={item.id} className="rounded-lg border p-3 text-xs">
          <p className="font-medium text-sm">{errorMessage(item.category).title}{item.count>1?` · ×${item.count}`:''}</p>
          <p className="text-muted-foreground">{item.source} · {new Date(item.lastAt).toLocaleTimeString()}</p>
          <p className="mt-1">{errorMessage(item.category).guidance}</p>
        </div>)}
      </div>
      <DialogFooter><Button variant="outline" disabled={!entries.length} onClick={()=>{clearNotifications();setCopied(false);}}>Clear history</Button><Button variant="outline" disabled={!entries.length} onClick={async()=>setCopied(await copyText(diagnosticSummary(entries)))}><Copy aria-hidden="true" />{copied?'Copied':'Copy diagnostic summary'}</Button></DialogFooter>
    </DialogContent>
  </Dialog>;
}
