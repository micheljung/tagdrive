const UNITS = ['B', 'KB', 'MB', 'GB', 'TB', 'PB'];

/** Decimal (SI) units, matching how storage is sold: 1 GB = 10^9 bytes. */
export function bytes(n: number): string {
  if (!Number.isFinite(n) || n < 0) return '—';
  if (n < 1000) return `${n} B`;
  let i = 0;
  let v = n;
  while (v >= 1000 && i < UNITS.length - 1) {
    v /= 1000;
    i++;
  }
  return `${v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2)} ${UNITS[i]}`;
}

const dateFmt = new Intl.DateTimeFormat(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
const timeFmt = new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' });

/** Today → time; otherwise date. */
export function when(ms: number | null | undefined): string {
  if (!ms) return '—';
  const d = new Date(ms);
  const now = new Date();
  if (d.toDateString() === now.toDateString()) return timeFmt.format(d);
  return dateFmt.format(d);
}

export function fullDate(ms: number | null | undefined): string {
  return ms ? new Date(ms).toLocaleString() : '';
}

/** Parses "10 GB", "500 MB", "1.5 TB" or plain bytes. */
export function parseBytes(s: string): number | null {
  const m = /^\s*(\d+(?:\.\d+)?)\s*([kmgtp]?i?b?)?\s*$/i.exec(s);
  if (!m) return null;
  const v = Number(m[1]);
  const u = (m[2] ?? '').toLowerCase().replace(/b$/, '');
  const pow = ['', 'k', 'm', 'g', 't', 'p'];
  const bin = u.endsWith('i');
  const i = pow.indexOf(bin ? u.slice(0, -1) : u);
  if (i < 0) return null;
  return Math.round(v * (bin ? 1024 : 1000) ** i);
}

/** Usage ratio clamped to [0, 1]. */
export function ratio(used: number, quota: number): number {
  if (quota <= 0) return used > 0 ? 1 : 0;
  return Math.min(1, Math.max(0, used / quota));
}

export const LABEL_COLORS = [
  '#e5484d',
  '#f76b15',
  '#e2a336',
  '#46a758',
  '#12a594',
  '#0090ff',
  '#3e63dd',
  '#8e4ec6',
  '#d6409f',
  '#8d8d86',
];
