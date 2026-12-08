// Scheduled sends, as the page holds them (`#2884 vibe-talk-scheduled-send-and-drafts-list`). The
// SERVER owns every scheduled send: the page hands one over the moment the owner picks a time, and
// the server posts it then, with no page open (owner, 2026-12-07: "The scheduled event is happening
// inside the server even if my client is fully offline"). This keeps the server's list as last
// read (GET /api/v1/scheduled, on every stream connect) and as each live `scheduled` event changes
// it, and says what the Send later picker offers: its quick times and the words for a time.

/** Where a scheduled send stands, as the server names it. */
export type ScheduledStateName =
  | "pending" | "sending" | "sent" | "partial" | "failed" | "uncertain" | "missed" | "held" | "cancelled";

/** What its post came to. */
export interface ScheduledOutcomeLike {
  readonly posted?: readonly string[];
  readonly unsent?: string;
  readonly detail?: string;
}

/** One scheduled send, as the server answers it (the contract's `ScheduledSend`). */
export interface ScheduledSendLike {
  readonly id: string;
  readonly channel_id: string;
  readonly thread_id?: string | null;
  readonly reply_to?: string | null;
  readonly post_to_main?: boolean;
  readonly raw?: boolean;
  readonly text: string;
  readonly send_at_ms: number;
  readonly created_ms: number;
  readonly updated_ms: number;
  readonly version: number;
  readonly state: ScheduledStateName;
  readonly attempt_ms?: number | null;
  readonly outcome?: ScheduledOutcomeLike | null;
  readonly device_label?: string;
}

/** The states that wait for the owner: it did not simply go, and they should see it. */
const NEEDS_OWNER: readonly ScheduledStateName[] = ["failed", "uncertain", "missed", "held", "partial"];

/** Whether `send` waits for the owner's act. */
export function needsOwner(send: { readonly state: ScheduledStateName }): boolean {
  return NEEDS_OWNER.includes(send.state);
}

/** Whether `send` is still the owner's business: waiting, under way, or needing them. */
export function scheduledOpen(send: { readonly state: ScheduledStateName }): boolean {
  return send.state !== "sent" && send.state !== "cancelled";
}

/** Whether the owner may still change `send`: edit it, send it now or cancel it. */
export function scheduledChangeable(send: { readonly state: ScheduledStateName }): boolean {
  return send.state === "pending" || send.state === "missed" || send.state === "held" || send.state === "failed";
}

/** A new scheduled send's id, from the time and a random part: `sched-<ms36>-<rand>`. */
export function scheduledId(nowMs: number, random: () => number = Math.random): string {
  const part = Math.floor(random() * 36 ** 6).toString(36).padStart(6, "0");
  return `sched-${Math.max(0, Math.floor(nowMs)).toString(36)}-${part}`;
}

/** One quick time the picker offers: its key, its label, and when it is. */
export interface QuickTime {
  readonly key: "hour" | "tomorrow" | "monday";
  readonly label: string;
  readonly at: number;
}

/** The hour of the morning the quick times name: 9:00. */
const MORNING_HOUR = 9;

/**
 * The picker's quick times at `nowMs`, in the device's own zone: in an hour (to the next whole
 * minute), tomorrow at 9:00 AM, and Monday at 9:00 AM, which is left out when tomorrow is Monday.
 * Each is a local wall-clock time, so a daylight-saving change between now and then moves nothing:
 * 9:00 AM is 9:00 AM on the day itself.
 */
export function quickTimes(nowMs: number, locale?: string): QuickTime[] {
  const now = new Date(nowMs);
  const minute = 60_000;
  const hour = Math.ceil((nowMs + 60 * minute) / minute) * minute;
  const tomorrow = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1, MORNING_HOUR, 0, 0, 0);
  const toMonday = ((8 - now.getDay()) % 7) || 7;
  const monday = new Date(now.getFullYear(), now.getMonth(), now.getDate() + toMonday, MORNING_HOUR, 0, 0, 0);
  const times: QuickTime[] = [
    { key: "hour", label: "In 1 hour", at: hour },
    { key: "tomorrow", label: `Tomorrow ${clockWords(tomorrow.getTime(), locale)}`, at: tomorrow.getTime() },
  ];
  if (toMonday !== 1) times.push({ key: "monday", label: `Monday ${clockWords(monday.getTime(), locale)}`, at: monday.getTime() });
  return times;
}

/** `atMs`'s time of day, as the device writes it ("9:00 AM"). */
export function clockWords(atMs: number, locale?: string): string {
  return new Date(atMs).toLocaleTimeString(locale, { hour: "numeric", minute: "2-digit" });
}

/**
 * When `atMs` is, in a few words from `nowMs`: "Today 3:40 PM", "Tomorrow 9:00 AM", "Mon 9:00 AM"
 * within the week ahead, else "Dec 20, 9:00 AM" (with the year when it is not this one).
 */
export function timeWords(atMs: number, nowMs: number, locale?: string): string {
  const at = new Date(atMs);
  const now = new Date(nowMs);
  const day = (date: Date): number => new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
  const days = Math.round((day(at) - day(now)) / 86_400_000);
  const clock = clockWords(atMs, locale);
  if (days === 0) return `Today ${clock}`;
  if (days === 1) return `Tomorrow ${clock}`;
  if (days === -1) return `Yesterday ${clock}`;
  if (days > 1 && days < 7) return `${at.toLocaleDateString(locale, { weekday: "short" })} ${clock}`;
  const date = at.toLocaleDateString(locale, at.getFullYear() === now.getFullYear()
    ? { month: "short", day: "numeric" }
    : { month: "short", day: "numeric", year: "numeric" });
  return `${date}, ${clock}`;
}

/** A `datetime-local` input's value for `atMs`, in the device's zone ("2026-12-08T09:00"). */
export function localInputValue(atMs: number): string {
  const at = new Date(atMs);
  const two = (value: number): string => String(value).padStart(2, "0");
  return `${at.getFullYear()}-${two(at.getMonth() + 1)}-${two(at.getDate())}T${two(at.getHours())}:${two(at.getMinutes())}`;
}

/** The time a `datetime-local` value names, in the device's zone; NaN for one that does not parse. */
export function fromLocalInput(value: string): number {
  const found = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})$/.exec(String(value || "").trim());
  if (!found) return Number.NaN;
  const [, year, month, date, hours, minutes] = found.map(Number) as [number, number, number, number, number, number];
  return new Date(year, month - 1, date, hours, minutes, 0, 0).getTime();
}

/** The soonest a send may be scheduled, ahead of now (the server refuses sooner), in ms. */
export const SCHEDULE_MIN_LEAD_MS = 60_000;
/** The furthest ahead a send may be scheduled (the server's horizon), in ms. */
export const SCHEDULE_HORIZON_MS = 30 * 86_400_000;

/** Why `atMs` cannot be chosen at `nowMs`, or "" when it can. */
export function timeRefusal(atMs: number, nowMs: number): string {
  if (!Number.isFinite(atMs)) return "Choose a date and time.";
  if (atMs < nowMs + SCHEDULE_MIN_LEAD_MS) return "Choose a time at least a minute ahead.";
  if (atMs > nowMs + SCHEDULE_HORIZON_MS) return "Choose a time within 30 days.";
  return "";
}

/** The page's copy of the server's scheduled sends. */
export interface ScheduledStore {
  /** Every send held, soonest first. */
  list(): ScheduledSendLike[];
  /** One send by id. */
  byId(id: string): ScheduledSendLike | undefined;
  /** Take the server's whole list (a GET), replacing what was held. */
  replace(sends: readonly ScheduledSendLike[]): void;
  /** Take one send as the server answered it (a write's answer or a live event); an older version is ignored. */
  apply(send: ScheduledSendLike): void;
  /** Call `listener` after every change. */
  onChange(listener: () => void): () => void;
}

/** An empty copy. */
export function createScheduledStore(): ScheduledStore {
  const sends = new Map<string, ScheduledSendLike>();
  const listeners = new Set<() => void>();
  const changed = (): void => {
    for (const listener of [...listeners]) listener();
  };
  return {
    list: () => [...sends.values()].sort((a, b) => a.send_at_ms - b.send_at_ms || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)),
    byId: (id) => sends.get(id),
    replace(next) {
      sends.clear();
      for (const send of next) sends.set(send.id, send);
      changed();
    },
    apply(send) {
      const held = sends.get(send.id);
      if (held && held.version > send.version) return;
      sends.set(send.id, send);
      changed();
    },
    onChange(listener) {
      listeners.add(listener);
      return () => listeners.delete(listener);
    },
  };
}
