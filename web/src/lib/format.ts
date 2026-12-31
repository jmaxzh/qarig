import { t } from './i18n';

const SECOND = 1_000;
const MINUTE = 60 * SECOND;
const HOUR = 60 * MINUTE;

const pad2 = (n: number): string => String(n).padStart(2, '0');

/** Exact duration: `42s`, `27m 14s`, `1h 05m`. */
export function formatDuration(ms: number): string {
  const safe = Math.max(0, ms);
  if (safe < MINUTE) return t.time.seconds(Math.floor(safe / SECOND));
  if (safe < HOUR) {
    const m = Math.floor(safe / MINUTE);
    const s = Math.floor((safe % MINUTE) / SECOND);
    return t.time.minutesSeconds(m, pad2(s));
  }
  const h = Math.floor(safe / HOUR);
  const m = Math.floor((safe % HOUR) / MINUTE);
  return t.time.hoursMinutesPadded(h, pad2(m));
}

/** Coarse duration for labels: `14m`, `2h`, `45s`. */
export function formatSpan(ms: number): string {
  const safe = Math.max(0, ms);
  if (safe < MINUTE) return t.time.seconds(Math.floor(safe / SECOND));
  if (safe < HOUR) return t.time.minutes(Math.floor(safe / MINUTE));
  const h = Math.floor(safe / HOUR);
  const m = Math.floor((safe % HOUR) / MINUTE);
  return m === 0 ? t.time.hours(h) : t.time.hoursMinutes(h, m);
}

/** Like `formatSpan`, for places as narrow as a status tag. */
export function formatSpanShort(ms: number): string {
  const safe = Math.max(0, ms);
  if (safe < MINUTE) return t.time.seconds(Math.floor(safe / SECOND));
  if (safe < HOUR) return t.time.minutesShort(Math.floor(safe / MINUTE));
  const h = Math.floor(safe / HOUR);
  const m = Math.floor((safe % HOUR) / MINUTE);
  return m === 0 ? t.time.hours(h) : t.time.hoursMinutesShort(h, m);
}

export function formatAgo(ms: number): string {
  if (ms < SECOND) return t.time.justNow;
  return t.time.ago(formatSpan(ms));
}

/** `1.2M`, `86k`, `8.4k`, `980`. */
export function formatTokens(n: number): string {
  if (n < 1_000) return String(n);
  if (n < 10_000) return `${(n / 1_000).toFixed(1)}k`;
  if (n < 1_000_000) return `${Math.round(n / 1_000)}k`;
  return `${(n / 1_000_000).toFixed(1)}M`;
}

export function formatExactNumber(n: number): string {
  return n.toLocaleString('en-US');
}

// 24-hour digits, the same in every language of the board.
const clockFormat = new Intl.DateTimeFormat('en-GB', { hour: '2-digit', minute: '2-digit', hour12: false });
const clockSecondsFormat = new Intl.DateTimeFormat('en-GB', {
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
  hour12: false,
});

/** `12 KB`, `1.4 MB`, `9.0 GB`. */
export function formatBytes(bytes: number): string {
  if (bytes < 1_000) return `${bytes} B`;
  if (bytes < 1_000_000) return `${Math.round(bytes / 1_000)} KB`;
  if (bytes < 1_000_000_000) return `${(bytes / 1_000_000).toFixed(1)} MB`;
  return `${(bytes / 1_000_000_000).toFixed(1)} GB`;
}

/** Local wall-clock time, `15:42`. */
export function formatClock(iso: string | number): string {
  return clockFormat.format(new Date(iso));
}

/** Local wall-clock time with seconds, `15:42:07`. */
export function formatClockSeconds(iso: string | number): string {
  return clockSecondsFormat.format(new Date(iso));
}

/** `15:42` today, otherwise `Dec 20 15:42`. */
export function formatStarted(iso: string, now: number): string {
  const date = new Date(iso);
  const today = new Date(now);
  if (date.toDateString() === today.toDateString()) return formatClock(iso);
  return `${t.time.day(date)} ${formatClock(iso)}`;
}

/** First meaningful line of a Markdown document, without heading or emphasis markers. */
export function firstLine(markdown: string): string {
  const line = markdown
    .split('\n')
    .map((l) => l.trim())
    .find((l) => l.length > 0);
  if (!line) return '';
  return line
    .replace(/^#{1,6}\s+/, '')
    .replace(/[*_`]/g, '')
    .trim();
}

export function lineCount(text: string): number {
  return text.length === 0 ? 0 : text.split('\n').length;
}
