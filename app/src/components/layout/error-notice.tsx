import { AlertCircle, X } from 'lucide-react';
import { classifyError, errorMessage } from '@/lib/error-state';
export function ErrorNotice({error,connectionFailed=false,recovering=false,onReconnect,onDismiss}:{error:string;connectionFailed?:boolean;recovering?:boolean;onReconnect:()=>void;onDismiss:()=>void}) {
  const category=classifyError(error,connectionFailed?'connection':'unknown');
  const message=errorMessage(category);
  return <div role="alert" className="flex shrink-0 items-start gap-3 border-b bg-destructive/5 px-4 py-2 text-sm">
    <AlertCircle className="mt-0.5 size-4 shrink-0 text-destructive" aria-hidden="true" />
    <div className="min-w-0 flex-1">
      <p className="font-medium text-destructive">{message.title}</p><p className="text-xs text-muted-foreground">{message.guidance}</p>
      <details className="mt-1 text-xs"><summary className="cursor-pointer">Engine details</summary><pre className="mt-1 max-h-36 overflow-auto whitespace-pre-wrap break-words">{error}</pre></details>
      {(connectionFailed||category==='connection') && <button type="button" disabled={recovering} onClick={onReconnect} className="mt-1 rounded border px-2 py-1 text-xs disabled:opacity-50">{recovering?'Reconnecting…':'Reconnect'}</button>}
    </div>
    <button type="button" onClick={onDismiss} aria-label="Dismiss error" className="rounded p-1 hover:bg-muted"><X className="size-4" aria-hidden="true" /></button>
  </div>;
}
