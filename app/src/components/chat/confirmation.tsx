import { useState } from 'react';
import { BanIcon, CircleCheckIcon, MessageCircleQuestionIcon, TerminalIcon } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from '@/components/ui/item';
import { Trace, TraceIcon, TraceLine, TraceTitle } from '@/components/ui/trace';

export interface ConfirmationRequest {
  id: string;
  /** The command the assistant wants to run. */
  command: string;
  state: 'requested' | 'approved' | 'denied' | 'resolved';
  kind?: 'command' | 'files' | 'question';
  reason?: string;
  cwd?: string;
  /** What "always allow" would cover this session; absent when the call must be asked every time. */
  remember?: string;
  /** For `kind: 'question'`: the choices the agent offers. */
  options?: { label: string; description?: string }[];
  multiSelect?: boolean;
  /** For `kind: 'question'`: what the user answered. */
  answer?: string;
}

interface ConfirmationProps {
  request: ConfirmationRequest;
  onApprove: () => void;
  onDeny: () => void;
  /** Allow, and stop asking about `request.remember` for this session. */
  onAlways?: () => void;
  /** Answers a question (`kind: 'question'`); an empty answer skips it. */
  onAnswer?: (answer: string) => void;
  /** Where this request is in the queue ("1 จาก 3"), shown when several are waiting. */
  position?: string;
  className?: string;
}

/** A question from the agent: pick an option (or several), or answer in your own words. */
function QuestionCard({ request, onAnswer, position, className }: { request: ConfirmationRequest; onAnswer: (answer: string) => void; position?: string; className?: string }) {
  const [picked, setPicked] = useState<string[]>([]);
  const [own, setOwn] = useState('');
  const options = request.options || [];
  const submit = () => onAnswer([...picked, own.trim()].filter(Boolean).join(', '));
  return (
    <Item size="sm" variant="outline" className={className}>
      <ItemMedia variant="icon">
        <MessageCircleQuestionIcon aria-hidden="true" />
      </ItemMedia>
      <ItemContent>
        <ItemTitle className="min-w-0">
          <span className="min-w-0">{request.command}</span>
          {position && <span className="ml-auto shrink-0 text-xs font-normal text-muted-foreground">{position}</span>}
        </ItemTitle>
        {request.multiSelect && <ItemDescription>Pick any that apply.</ItemDescription>}
        <div className="mt-2 flex flex-col gap-1.5" role="group" aria-label="Choices">
          {options.map(option => {
            const on = picked.includes(option.label);
            return (
              <button
                key={option.label}
                type="button"
                aria-pressed={on}
                onClick={() => (request.multiSelect ? setPicked(on ? picked.filter(l => l !== option.label) : [...picked, option.label]) : onAnswer(option.label))}
                className={`rounded-md border px-3 py-2 text-left text-sm transition-colors hover:bg-accent ${on ? 'border-primary bg-accent' : ''}`}
              >
                <span className="font-medium">{option.label}</span>
                {option.description && <span className="block text-xs text-muted-foreground">{option.description}</span>}
              </button>
            );
          })}
        </div>
        <form
          className="mt-2 flex gap-2"
          onSubmit={event => {
            event.preventDefault();
            submit();
          }}
        >
          <Input value={own} onChange={e => setOwn(e.target.value)} placeholder={options.length ? 'Or answer in your own words' : 'Your answer'} aria-label="Your answer" />
          <Button type="submit" size="sm" disabled={!own.trim() && picked.length === 0}>
            Send
          </Button>
          <Button type="button" size="sm" variant="ghost" onClick={() => onAnswer('')}>
            Skip
          </Button>
        </form>
      </ItemContent>
    </Item>
  );
}

export function Confirmation({ request, onApprove, onDeny, onAlways, onAnswer, position, className }: ConfirmationProps) {
  if (request.kind === 'question') {
    if (request.state === 'requested' && onAnswer) return <QuestionCard request={request} onAnswer={onAnswer} position={position} className={className} />;
    return (
      <Trace>
        <TraceLine>
          <TraceIcon>
            <MessageCircleQuestionIcon aria-hidden="true" />
          </TraceIcon>
          <TraceTitle>
            {request.command} <span className="text-muted-foreground">— {request.answer || 'skipped'}</span>
          </TraceTitle>
        </TraceLine>
      </Trace>
    );
  }
  if (request.state === 'requested') {
    return (
      <Item size="sm" variant="outline" className={className}>
        <ItemMedia variant="icon">
          <TerminalIcon aria-hidden="true" />
        </ItemMedia>
        <ItemContent>
          <ItemTitle className="min-w-0">
            <span className="min-w-0">{request.kind === 'files' ? 'Allow file changes?' : 'Allow command once?'}</span>
            {position && <span className="ml-auto shrink-0 text-xs font-normal text-muted-foreground">{position}</span>}
          </ItemTitle>
          <ItemDescription>{request.reason || 'ant is waiting for your decision.'}</ItemDescription>
          <pre className="mt-2 max-h-52 overflow-auto whitespace-pre-wrap break-all text-xs">{request.command}</pre>
          {request.cwd && <p className="mt-1 break-all text-xs text-muted-foreground">{request.cwd}</p>}
          {request.remember && onAlways && (
            <p className="mt-1 text-xs text-muted-foreground">Always allow covers {request.remember} for this session.</p>
          )}
        </ItemContent>
        <ItemActions>
          <Button onClick={onDeny} size="sm" variant="outline">
            Deny
          </Button>
          {request.remember && onAlways && (
            <Button onClick={onAlways} size="sm" variant="outline" title={`Also allow ${request.remember} for this session`}>
              Always allow
            </Button>
          )}
          <Button onClick={onApprove} size="sm">
            Approve
          </Button>
        </ItemActions>
      </Item>
    );
  }

  const approved = request.state === 'approved';
  return (
    <Trace>
      <TraceLine>
        <TraceIcon>{approved ? <CircleCheckIcon aria-hidden="true" /> : <BanIcon aria-hidden="true" />}</TraceIcon>
        <TraceTitle>
          {approved ? 'Approved' : request.state === 'resolved' ? 'Resolved' : 'Denied'}{' '}
          <code className="font-mono">{request.command}</code>
        </TraceTitle>
      </TraceLine>
    </Trace>
  );
}
