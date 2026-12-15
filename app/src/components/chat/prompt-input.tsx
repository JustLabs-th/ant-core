import { useEffect, useRef, useState, type ChangeEvent, type ClipboardEvent, type DragEvent, type FormEvent, type KeyboardEvent, type ReactNode } from 'react';
import { ArrowUpIcon, FileIcon, PlusIcon, SquareIcon, XIcon, SparklesIcon } from 'lucide-react';
import { InputGroup, InputGroupAddon, InputGroupButton, InputGroupTextarea } from '@/components/ui/input-group';
import type { SlashCommand } from '@/lib/codex';
import { mergeAttachments } from '@/lib/chat-input';
import { SkillPicker } from '@/components/chat/skill-picker';
import { commandMatches, insertSkill } from '@/lib/integration-ux';

interface PromptInputProps {
  onSend: (text: string, files: File[]) => void | boolean | Promise<boolean | void>;
  placeholder?: string;
  disabled?: boolean;
  controls?: ReactNode;
  /** Text to put in the box; applied when it changes. */
  draft?: { text: string; key: number } | null;
  sending?: boolean;
  running?: boolean;
  onStop?: () => void;
  /** What typing `/` offers. */
  commands?: SlashCommand[];
}

/** A small preview of an attached image. */
function Thumb({ file }: { file: File }) {
  const [url, setUrl] = useState('');
  useEffect(() => {
    const u = URL.createObjectURL(file);
    setUrl(u);
    return () => URL.revokeObjectURL(u);
  }, [file]);
  return url ? <img src={url} alt="" className="size-8 shrink-0 rounded object-cover" /> : null;
}

const KIND: Record<SlashCommand['kind'], string> = { app: 'app', command: 'command', skill: 'skill' };

export function PromptInput({
  onSend,
  placeholder = 'Type a message...',
  disabled = false,
  controls,
  draft,
  sending = false,
  running = false,
  onStop,
  commands = [],
}: PromptInputProps) {
  const [text, setText] = useState('');
  const [files, setFiles] = useState<File[]>([]);
  const [attachmentNotice, setAttachmentNotice] = useState('');
  const [submitError, setSubmitError] = useState('');
  const [dragging, setDragging] = useState(false);
  const dragDepth = useRef(0);
  const submitLock = useRef(false);
  const currentFiles = useRef<File[]>([]);
  function updateFiles(next: File[]) {
    currentFiles.current = next;
    setFiles(next);
  }
  function addFiles(incoming: File[]) {
    const result = mergeAttachments(currentFiles.current, incoming);
    updateFiles(result.files);
    setAttachmentNotice(result.notices.join(' · '));
  }
  const formRef = useRef<HTMLFormElement>(null);
  const inputRef = useRef<HTMLInputElement>(null);
  const [submitting, setSubmitting] = useState(false);
  const [highlight, setHighlight] = useState(0);
  const [menuClosed, setMenuClosed] = useState(false);
  const [skillOpen, setSkillOpen] = useState(false);
  const skills = commands.filter(command => command.kind === 'skill' && !!command.path);
  // The menu shows while the first word is a `/name` being typed.
  const typed = /^\/([^\s/]*)$/.exec(text)?.[1];
  const matches =
    typed === undefined || menuClosed
      ? []
      : commandMatches(commands, typed).slice(0, 8);
  const active = Math.min(highlight, Math.max(0, matches.length - 1));
  const choose = (command: SlashCommand) => {
    setText(`/${command.name} `);
    setHighlight(0);
  };
  const canSend = !disabled && !sending && !running && !submitting && text.trim().length > 0;
  // A draft handed in from outside replaces the text.
  useEffect(() => {
    if (draft) setText(draft.text);
  }, [draft]);

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!canSend || submitLock.current) return;
    submitLock.current = true;
    setSubmitError('');
    setSubmitting(true);
    const sentText = text;
    const sentFiles = files;
    try {
      const accepted = await onSend(text.trim(), sentFiles);
      if (accepted !== false) {
        setText(current => (current === sentText ? '' : current));
        // Keep attachments added while the request was being accepted.
        updateFiles(currentFiles.current.filter(file => !sentFiles.includes(file)));
        setAttachmentNotice('');
      } else {
        setSubmitError('Message not sent. Your draft is still here.');
      }
    } catch (error) {
      setSubmitError(error instanceof Error ? error.message : 'Message not sent. Try again.');
    } finally {
      submitLock.current = false;
      setSubmitting(false);
    }
  }

  function handleKeyDown(event: KeyboardEvent<HTMLTextAreaElement>) {
    // Do not intercept Thai or other IME composition, including slash-menu navigation.
    if (event.nativeEvent.isComposing || event.keyCode === 229) return;
    if (matches.length > 0) {
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault();
        const step = event.key === 'ArrowDown' ? 1 : -1;
        setHighlight((active + step + matches.length) % matches.length);
        return;
      }
      if ((event.key === 'Tab' && !event.shiftKey) || (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing)) {
        const pick = matches[active];
        // Enter on a name typed out in full sends it; otherwise it completes the name.
        if (!(event.key === 'Enter' && pick.name === typed)) {
          event.preventDefault();
          choose(pick);
          return;
        }
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        setMenuClosed(true);
        return;
      }
    }
    // Enter sends, Shift+Enter adds a line. Ignore Enter while an IME (e.g. Thai) is composing.
    if (event.key === 'Enter' && !event.shiftKey && !event.nativeEvent.isComposing) {
      event.preventDefault();
      formRef.current?.requestSubmit();
    }
  }

  function handleFiles(event: ChangeEvent<HTMLInputElement>) {
    const picked = Array.from(event.target.files ?? []);
    if (picked.length > 0 && !disabled) addFiles(picked);
    event.target.value = '';
  }

  // Ctrl+V of a screenshot or copied file attaches it; plain text pastes as usual.
  function handlePaste(event: ClipboardEvent<HTMLTextAreaElement>) {
    const pasted = Array.from(event.clipboardData.items)
      .filter(item => item.kind === 'file')
      .map(item => item.getAsFile())
      .filter((file): file is File => !!file);
    if (pasted.length === 0 || disabled) return;
    // Preserve ordinary text when the clipboard includes both text and files.
    if (!event.clipboardData.getData('text/plain')) event.preventDefault();
    const stamp = new Date().toISOString().slice(0, 19).replace(/[-:T]/g, '');
    const named = pasted.map((file, i) =>
      // Screenshots arrive as "image.png"; give each its own name.
      file.name && file.name !== 'image.png'
        ? file
        : new File([file], `pasted-${stamp}${pasted.length > 1 ? `-${i + 1}` : ''}.${file.type.split('/')[1] || 'png'}`, { type: file.type }),
    );
    addFiles(named);
  }

  function hasFiles(event: DragEvent<HTMLFormElement>) {
    return Array.from(event.dataTransfer.types).includes('Files');
  }
  return (
    <form ref={formRef} onSubmit={handleSubmit} className="relative"
      onDragEnter={event => {
        if (!hasFiles(event)) return;
        event.preventDefault();
        dragDepth.current++;
        if (!disabled) setDragging(true);
      }}
      onDragOver={event => {
        if (!hasFiles(event)) return;
        event.preventDefault();
        event.dataTransfer.dropEffect = disabled ? 'none' : 'copy';
      }}
      onDragLeave={event => {
        if (!hasFiles(event)) return;
        dragDepth.current = Math.max(0, dragDepth.current - 1);
        if (!dragDepth.current) setDragging(false);
      }}
      onDrop={event => {
        if (!hasFiles(event)) return;
        event.preventDefault();
        dragDepth.current = 0;
        setDragging(false);
        if (!disabled) addFiles(Array.from(event.dataTransfer.files));
      }}
    >
      {dragging && <div className="pointer-events-none absolute inset-0 z-30 grid place-items-center rounded-2xl border-2 border-dashed border-primary bg-background/95 text-sm font-medium">Drop files to attach</div>}
      {matches.length > 0 && (
        <ul
          id="slash-menu"
          role="listbox"
          aria-label="Commands"
          className="absolute inset-x-0 bottom-full z-20 mb-2 max-h-72 overflow-auto rounded-xl border bg-popover p-1 text-popover-foreground shadow-lg"
        >
          {matches.map((command, index) => (
            <li
              key={`${command.kind}:${command.name}`}
              role="option"
              aria-selected={index === active}
              onMouseDown={event => {
                event.preventDefault();
                choose(command);
              }}
              onMouseEnter={() => setHighlight(index)}
              className={`flex cursor-pointer items-baseline gap-3 rounded-lg px-3 py-1.5 text-sm ${index === active ? 'bg-accent text-accent-foreground' : ''}`}
            >
              <span className="shrink-0 font-mono">
                /{command.name}
                {command.args && <span className="text-muted-foreground"> {command.args}</span>}
              </span>
              <span className="min-w-0 flex-1 truncate text-xs text-muted-foreground">{command.description}</span>
              <span className="shrink-0 text-[10px] uppercase tracking-wide text-muted-foreground">{KIND[command.kind]}</span>
            </li>
          ))}
        </ul>
      )}
      <input ref={inputRef} type="file" multiple disabled={disabled} tabIndex={-1} className="sr-only" onChange={handleFiles} />
      <InputGroup className="glow-ring rounded-2xl border-border/60 bg-background/55 shadow-lg backdrop-blur-lg transition-colors has-[[data-slot=input-group-control]:focus-visible]:border-border/60 has-[[data-slot=input-group-control]:focus-visible]:ring-0 has-disabled:bg-background/55 has-disabled:opacity-100 dark:bg-background/55 dark:has-disabled:bg-background/55">
        {files.length > 0 && (
          <InputGroupAddon align="block-start" className="max-h-28 flex-wrap gap-1.5 overflow-y-auto">
            {files.map((file, index) => (
              <span
                key={`${file.name}-${index}`}
                className="flex max-w-48 items-center gap-1.5 rounded-lg border bg-muted/50 py-1 pr-1 pl-2 text-xs text-foreground"
              >
                {file.type.startsWith('image/') ? <Thumb file={file} /> : <FileIcon className="size-3.5 shrink-0" aria-hidden="true" />}
                <span className="truncate" title={file.name}>{file.name}</span>
                <button
                  type="button"
                  aria-label={`Remove ${file.name}`}
                  onClick={() => { updateFiles(currentFiles.current.filter((_, i) => i !== index)); setAttachmentNotice(''); }}
                  className="rounded p-0.5 text-muted-foreground hover:bg-muted hover:text-foreground"
                >
                  <XIcon className="size-3" aria-hidden="true" />
                </button>
              </span>
            ))}
          </InputGroupAddon>
        )}
        <InputGroupTextarea
          aria-label="Message"
          className="min-h-14 max-h-[30svh] overflow-y-auto p-3"
          onChange={event => {
            setText(event.target.value);
            setSubmitError('');
            setMenuClosed(false);
            setHighlight(0);
          }}
          aria-expanded={matches.length > 0}
          aria-controls={matches.length ? "slash-menu" : undefined}
          onKeyDown={handleKeyDown}
          onPaste={handlePaste}
          placeholder={placeholder}
          value={text}
        />
        <InputGroupAddon align="block-end" className="flex-wrap">
          <InputGroupButton
            type="button"
            aria-label="Attach files" title="Attach images or UTF-8 text files (up to 10 MB each)"
            className="rounded-full"
            disabled={disabled}
            onClick={() => inputRef.current?.click()}
            size="icon-sm"
            variant="outline"
          >
            <PlusIcon aria-hidden="true" />
          </InputGroupButton>
          {skills.length > 0 && <InputGroupButton type="button" size="xs" variant="ghost" disabled={disabled || running || submitting} aria-label="Browse skills" onClick={() => setSkillOpen(true)}><SparklesIcon aria-hidden="true" />Skills</InputGroupButton>}
          {controls}
          {running ? (
            <InputGroupButton
              type="button"
              aria-label="Stop"
              className="ms-auto rounded-full"
              size="icon-sm"
              variant="default"
              onClick={onStop}
            >
              <SquareIcon className="size-3" fill="currentColor" aria-hidden="true" />
            </InputGroupButton>
          ) : (
            <InputGroupButton
              type="submit"
              aria-label="Send"
              className="ms-auto rounded-full"
              disabled={!canSend}
              size="icon-sm"
              variant="default"
            >
              <ArrowUpIcon aria-hidden="true" />
            </InputGroupButton>
          )}
        </InputGroupAddon>
      </InputGroup>
      {skillOpen && <SkillPicker skills={skills} open={skillOpen} onOpenChange={setSkillOpen} onSelect={skill => { setText(current => insertSkill(current, skill.name)); setMenuClosed(true); setSkillOpen(false); }} />}
      {attachmentNotice && <p role="status" className="mt-1 break-words text-xs text-destructive">{attachmentNotice}</p>}
      {submitError && <p role="alert" className="mt-1 break-words text-xs text-destructive">{submitError}</p>}
      <p className="mt-1 text-center text-[11px] text-muted-foreground">Enter to send · Shift+Enter for a new line</p>
    </form>
  );
}
