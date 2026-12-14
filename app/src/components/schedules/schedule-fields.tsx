import { Button } from '@/components/ui/button';
import { Input } from '@/components/ui/input';
import { DAYS, changeKind, type When, type WhenKind } from '@/lib/schedule';

/** The class of a plain select next to the form's inputs. */
export const field =
  'h-9 rounded-md border bg-transparent px-3 text-sm shadow-xs outline-none focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30';

const LABELS: Record<WhenKind, string> = {
  daily: 'Every day',
  weekdays: 'Weekdays',
  weekly: 'On some days',
  hourly: 'Every hour',
  minutes: 'Every N minutes',
  cron: 'Custom (cron)',
  once: 'Once',
  manual: 'Only when I run it',
};

/** Every kind the Scheduled page offers. */
export const ALL_KINDS: WhenKind[] = ['daily', 'weekdays', 'weekly', 'hourly', 'minutes', 'cron', 'once', 'manual'];

/** The fields that say when: a kind, and what that kind needs (a time, days, minutes, a cron, a date). */
export function ScheduleFields({
  when,
  onChange,
  kinds = ALL_KINDS,
  cronLabel = 'Cron (local time)',
}: {
  when: When;
  onChange: (when: When) => void;
  kinds?: WhenKind[];
  cronLabel?: string;
}) {
  const w = when;
  return (
    <>
      <div className="flex flex-wrap items-end gap-3 text-sm">
        <label className="flex flex-col gap-1.5">
          When
          <select aria-label="When" className={field} value={w.kind} onChange={e => onChange(changeKind(w, e.target.value as WhenKind))}>
            {kinds.map(kind => (
              <option key={kind} value={kind}>
                {LABELS[kind]}
              </option>
            ))}
          </select>
        </label>
        {(w.kind === 'daily' || w.kind === 'weekdays' || w.kind === 'weekly') && (
          <label className="flex flex-col gap-1.5">
            Time
            <Input type="time" className="w-32" aria-label="Time" value={w.time} onChange={e => onChange({ ...w, time: e.target.value })} />
          </label>
        )}
        {w.kind === 'hourly' && (
          <label className="flex flex-col gap-1.5">
            Minute past
            <Input type="number" min={0} max={59} className="w-24" aria-label="Minute" value={w.minute} onChange={e => onChange({ ...w, minute: Number(e.target.value) })} />
          </label>
        )}
        {w.kind === 'minutes' && (
          <label className="flex flex-col gap-1.5">
            Minutes
            <select aria-label="Minutes" className={field} value={w.minutes} onChange={e => onChange({ ...w, minutes: Number(e.target.value) })}>
              {[5, 10, 15, 20, 30].map(n => (
                <option key={n} value={n}>
                  {n}
                </option>
              ))}
            </select>
          </label>
        )}
        {w.kind === 'cron' && (
          <label className="flex flex-col gap-1.5">
            {cronLabel}
            <Input className="w-44 font-mono" aria-label="Cron" value={w.cron} onChange={e => onChange({ ...w, cron: e.target.value })} placeholder="0 9 * * 1-5" spellCheck={false} />
          </label>
        )}
        {w.kind === 'once' && (
          <label className="flex flex-col gap-1.5">
            Date and time
            <Input type="datetime-local" className="w-56" aria-label="Date and time" value={w.at} onChange={e => onChange({ ...w, at: e.target.value })} />
          </label>
        )}
      </div>
      {w.kind === 'weekly' && (
        <div className="flex flex-wrap gap-1" role="group" aria-label="Days">
          {[1, 2, 3, 4, 5, 6, 0].map(d => {
            const on = w.days.includes(d);
            return (
              <Button key={d} type="button" size="sm" variant={on ? 'default' : 'outline'} aria-pressed={on} onClick={() => onChange({ ...w, days: on ? w.days.filter(x => x !== d) : [...w.days, d] })}>
                {DAYS[d]}
              </Button>
            );
          })}
        </div>
      )}
    </>
  );
}
