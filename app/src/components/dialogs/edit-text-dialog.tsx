import { useState } from 'react';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { Textarea } from '@/components/ui/textarea';

/** Edits one piece of text (a lesson, a SKILL.md). Mount it only while editing. */
export function EditTextDialog({
  title,
  description,
  initial,
  readOnly = false,
  rows = 6,
  mono = false,
  onSave,
  onDelete,
  onClose,
}: {
  title: string;
  description?: string;
  initial: string;
  readOnly?: boolean;
  rows?: number;
  mono?: boolean;
  /** Resolves when saved; a thrown error is shown and the dialog stays open. */
  onSave?: (text: string) => Promise<void>;
  onDelete?: () => Promise<void>;
  onClose: () => void;
}) {
  const [text, setText] = useState(initial);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  async function run(action: () => Promise<void>) {
    setBusy(true);
    setError('');
    try {
      await action();
      onClose();
    } catch (cause) {
      setError(String(cause));
    } finally {
      setBusy(false);
    }
  }
  return (
    <Dialog open onOpenChange={open => !open && !busy && onClose()}>
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
          {description && <DialogDescription className="break-all">{description}</DialogDescription>}
        </DialogHeader>
        <Textarea
          aria-label={title}
          value={text}
          readOnly={readOnly}
          rows={rows}
          onChange={e => setText(e.target.value)}
          className={`max-h-[60vh] ${mono ? 'font-mono text-xs' : ''}`}
        />
        {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
        <DialogFooter className="gap-2 sm:justify-between">
          <div>
            {onDelete && !readOnly && (
              <Button type="button" variant="ghost" className="text-destructive" disabled={busy} onClick={() => void run(onDelete)}>
                ลบ
              </Button>
            )}
          </div>
          <div className="flex gap-2">
            <Button type="button" variant="outline" disabled={busy} onClick={onClose}>
              {readOnly ? 'ปิด' : 'ยกเลิก'}
            </Button>
            {!readOnly && onSave && (
              <Button type="button" disabled={busy || text.trim() === initial.trim() || !text.trim()} onClick={() => void run(() => onSave(text))}>
                {busy ? 'กำลังบันทึก…' : 'บันทึก'}
              </Button>
            )}
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
