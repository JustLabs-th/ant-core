import { useState } from 'react';
import { BanIcon, CircleCheckIcon, MessageCircleQuestionIcon, TerminalIcon, ShieldCheckIcon, FilePenIcon } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { Item, ItemActions, ItemContent, ItemDescription, ItemMedia, ItemTitle } from '@/components/ui/item';
import { Trace, TraceIcon, TraceLine, TraceTitle } from '@/components/ui/trace';
import { approvalOutcome, canRememberApproval, approvalTitle } from '@/lib/approval-state';

export interface ConfirmationRequest {
  id: string;
  /** The command the assistant wants to run. */
  command: string;
  state: 'requested' | 'approved' | 'denied' | 'resolved' | 'expired';
  kind?: 'command' | 'files' | 'question' | 'permissions';
  /** Recorded only after the response transport succeeds. */
  decision?: 'approve' | 'always' | 'deny';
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
  /** Where this request is in the queue ("1 of 3"), shown when several are waiting. */
  position?: string;
  className?: string;
  disabled?: boolean;
}

/** A question from the agent: pick an option (or several), or answer in your own words. */
function QuestionCard({ request, onAnswer, position, className, disabled }: { request: ConfirmationRequest; onAnswer: (answer: string) => void; position?: string; className?: string; disabled?: boolean }) {
  const [picked, setPicked] = useState<string[]>([]);
  const [own, setOwn] = useState('');
  const options = request.options || [];
  const submit = () => { if (!disabled) onAnswer([...picked, own.trim()].filter(Boolean).join(', ')); };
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
                disabled={disabled}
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
          <Input disabled={disabled} value={own} onChange={e => setOwn(e.target.value)} placeholder={options.length ? 'Or answer in your own words' : 'Your answer'} aria-label="Your answer" />
          <Button type="submit" size="sm" disabled={disabled || (!own.trim() && picked.length === 0)}>
            Send
          </Button>
          <Button type="button" size="sm" variant="ghost" disabled={disabled} onClick={() => onAnswer('')}>
            Skip
          </Button>
        </form>
      </ItemContent>
    </Item>
  );
}

export function Confirmation({ request, onApprove, onDeny, onAlways, onAnswer, position, className, disabled = false }: ConfirmationProps) {
  const [confirmScope, setConfirmScope] = useState(false);
  const canRemember = canRememberApproval(request) && !!onAlways;
  const Icon = request.kind === 'permissions' ? ShieldCheckIcon : request.kind === 'files' ? FilePenIcon : TerminalIcon;
  if (request.kind === 'question') {
    if (request.state === 'requested' && onAnswer) return <QuestionCard request={request} onAnswer={onAnswer} position={position} className={className} disabled={disabled} />;
    return (
      <Trace>
        <TraceLine>
          <TraceIcon>
            <MessageCircleQuestionIcon aria-hidden="true" />
          </TraceIcon>
          <TraceTitle>
            {request.command} <span className="text-muted-foreground">— {approvalOutcome(request)}{request.answer ? `: ${request.answer}` : ''}</span>
          </TraceTitle>
        </TraceLine>
      </Trace>
    );
  }
  if (request.state === 'requested') {
    return (
      <Item size="sm" variant="outline" className={className}>
        <ItemMedia variant="icon">
          <Icon aria-hidden="true" />
        </ItemMedia>
        <ItemContent>
          <ItemTitle className="min-w-0">
            <span className="min-w-0">{approvalTitle(request.kind)}</span>
            {position && <span className="ml-auto shrink-0 text-xs font-normal text-muted-foreground">{position}</span>}
          </ItemTitle>
          <ItemDescription>{request.reason || 'ant is waiting for your decision.'}</ItemDescription>
          <pre className="mt-2 max-h-52 overflow-auto whitespace-pre-wrap break-all text-xs">{request.command}</pre>
          {request.cwd && <p className="mt-1 break-all text-xs text-muted-foreground">Working directory: {request.cwd}</p>}
          {request.kind === 'permissions' && <p className="mt-1 text-xs text-muted-foreground">Approval grants the requested access for this turn only, subject to company policy.</p>}
          {canRemember && (
            <p className="mt-1 text-xs text-muted-foreground">Session approval scope: {request.remember}. Only approve if this scope is appropriate.</p>
          )}
        </ItemContent>
        <ItemActions className="w-full flex-wrap justify-end">
          {confirmScope && canRemember ? (
            <>
              <p role="status" className="w-full text-xs text-muted-foreground">Confirm allowing this scope for the rest of the session: {request.remember}</p>
              <Button onClick={() => setConfirmScope(false)} disabled={disabled} size="sm" variant="outline">Cancel</Button>
              <Button onClick={() => { setConfirmScope(false); onAlways?.(); }} disabled={disabled} size="sm">Confirm session approval</Button>
            </>
          ) : (
            <>
              <Button onClick={onDeny} disabled={disabled} size="sm" variant="outline">Deny</Button>
              {canRemember && <Button onClick={() => setConfirmScope(true)} disabled={disabled} size="sm" variant="outline">Allow for session…</Button>}
              <Button onClick={onApprove} disabled={disabled} size="sm">{request.kind === 'permissions' ? 'Approve for turn' : 'Approve once'}</Button>
            </>
          )}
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
          {approvalOutcome(request)}{' '}
          <code className="font-mono">{request.command}</code>
        </TraceTitle>
      </TraceLine>
    </Trace>
  );
}
