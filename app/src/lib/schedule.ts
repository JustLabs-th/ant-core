// When something runs, as the schedule form shows it and as a five-field cron says it. Shared by the Scheduled
// page (tasks this app runs) and the worker jobs page (jobs ant-queen runs). Plain values, tested with Node alone.

export const DAYS = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];

/** The schedule as the form shows it. */
export type When =
  | { kind: 'daily'; time: string }
  | { kind: 'weekdays'; time: string }
  | { kind: 'weekly'; days: number[]; time: string }
  | { kind: 'hourly'; minute: number }
  | { kind: 'minutes'; minutes: number }
  | { kind: 'cron'; cron: string }
  | { kind: 'once'; at: string }
  | { kind: 'manual' };

export type WhenKind = When['kind'];

const pad = (n: number) => String(n).padStart(2, '0');
const hm = (time: string) => {
  const [h = '9', m = '0'] = time.split(':');
  return { h: Number(h), m: Number(m) };
};

export function toSchedule(w: When): { cron: string | null; fireAt: string | null } {
  switch (w.kind) {
    case 'daily': {
      const { h, m } = hm(w.time);
      return { cron: `${m} ${h} * * *`, fireAt: null };
    }
    case 'weekdays': {
      const { h, m } = hm(w.time);
      return { cron: `${m} ${h} * * 1-5`, fireAt: null };
    }
    case 'weekly': {
      const { h, m } = hm(w.time);
      return { cron: `${m} ${h} * * ${[...w.days].sort().join(',') || '1'}`, fireAt: null };
    }
    case 'hourly':
      return { cron: `${w.minute} * * * *`, fireAt: null };
    case 'minutes':
      return { cron: `*/${w.minutes} * * * *`, fireAt: null };
    case 'cron':
      return { cron: w.cron.trim(), fireAt: null };
    case 'once':
      return { cron: null, fireAt: w.at ? new Date(w.at).toISOString() : null };
    case 'manual':
      return { cron: null, fireAt: null };
  }
}

/** Reads a stored schedule back into the form; anything unusual stays as cron. */
export function fromSchedule(t: { cron?: string | null; fireAt?: string | null }): When {
  if (t.fireAt) {
    const d = new Date(t.fireAt);
    return { kind: 'once', at: `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}` };
  }
  if (!t.cron) return { kind: 'manual' };
  const [min, hour, dom, mon, dow] = t.cron.trim().split(/\s+/);
  const num = (s?: string) => (s !== undefined && /^\d+$/.test(s) ? Number(s) : null);
  const minute = num(min);
  const every = /^\*\/(\d+)$/.exec(min ?? '');
  if (every && hour === '*' && dom === '*' && mon === '*' && dow === '*') return { kind: 'minutes', minutes: Number(every[1]) };
  if (minute !== null && hour === '*' && dom === '*' && mon === '*' && dow === '*') return { kind: 'hourly', minute };
  const h = num(hour);
  if (minute !== null && h !== null && dom === '*' && mon === '*') {
    const time = `${pad(h)}:${pad(minute)}`;
    if (dow === '*') return { kind: 'daily', time };
    if (dow === '1-5') return { kind: 'weekdays', time };
    if (dow && /^[0-6](,[0-6])*$/.test(dow)) return { kind: 'weekly', days: dow.split(',').map(Number), time };
  }
  return { kind: 'cron', cron: t.cron };
}

/** The schedule in a few words. */
export function describeWhen(w: When): string {
  switch (w.kind) {
    case 'daily':
      return `Every day at ${w.time}`;
    case 'weekdays':
      return `Weekdays at ${w.time}`;
    case 'weekly':
      return `${w.days.map(d => DAYS[d]).join(', ')} at ${w.time}`;
    case 'hourly':
      return `Every hour at :${pad(w.minute)}`;
    case 'minutes':
      return `Every ${w.minutes} minutes`;
    case 'cron':
      return `cron ${w.cron}`;
    case 'once':
      return `Once, ${new Date(w.at).toLocaleString()}`;
    case 'manual':
      return 'Run by hand';
  }
}

/** The schedule after the person picks another kind: what carries over (the time, a cron already written) does. */
export function changeKind(w: When, kind: WhenKind): When {
  const time = 'time' in w ? w.time : '09:00';
  switch (kind) {
    case 'daily':
    case 'weekdays':
      return { kind, time };
    case 'weekly':
      return { kind, days: [1], time };
    case 'hourly':
      return { kind, minute: 0 };
    case 'minutes':
      return { kind, minutes: 30 };
    case 'cron':
      return { kind, cron: toSchedule(w).cron || '0 9 * * *' };
    case 'once':
      return { kind, at: '' };
    case 'manual':
      return { kind };
  }
}
