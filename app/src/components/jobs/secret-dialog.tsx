import { useState } from 'react';
import { Button } from '@/components/ui/button';
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog';

/** A webhook job's secret, shown once, with what the system that calls it needs. */
export function SecretDialog({
  job,
  secret,
  url,
  onClose,
}: {
  job: string;
  secret: string;
  url: string;
  onClose: () => void;
}) {
  const [copied, setCopied] = useState('');
  const copy = async (what: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopied(`Copied the ${what}.`);
    } catch {
      setCopied('Select the text to copy it.');
    }
  };
  return (
    <Dialog open onOpenChange={open => !open && onClose()}>
      <DialogContent className="max-w-xl">
        <DialogHeader>
          <DialogTitle>Webhook for {job}</DialogTitle>
          <DialogDescription>
            Have the other system send a POST request to this address, signed with the secret (X-Hub-Signature-256, as
            Gitea and GitHub do). The secret is shown only now; a new one replaces it.
          </DialogDescription>
        </DialogHeader>
        <div className="space-y-3 px-4">
          <div className="space-y-1">
            <p className="text-xs font-medium">Address</p>
            <code className="block rounded-md bg-muted p-2 font-mono text-xs break-all">{url}</code>
          </div>
          <div className="space-y-1">
            <p className="text-xs font-medium">Secret</p>
            <code className="block rounded-md bg-muted p-2 font-mono text-xs break-all">{secret}</code>
          </div>
          {copied && (
            <p role="status" className="text-xs text-muted-foreground">
              {copied}
            </p>
          )}
        </div>
        <DialogFooter>
          <Button variant="outline" onClick={() => void copy('address', url)}>
            Copy address
          </Button>
          <Button variant="outline" onClick={() => void copy('secret', secret)}>
            Copy secret
          </Button>
          <Button onClick={onClose}>I saved it</Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
