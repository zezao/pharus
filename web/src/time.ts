export type TimePreset = 'all' | '15m' | '1h' | '24h' | '7d';

const PRESET_DURATIONS_MS: Record<Exclude<TimePreset, 'all'>, number> = {
  '15m': 15 * 60 * 1000,
  '1h': 60 * 60 * 1000,
  '24h': 24 * 60 * 60 * 1000,
  '7d': 7 * 24 * 60 * 60 * 1000,
};

function nsFromNonNegativeMs(ms: number): string {
  const rounded = Math.max(0, Math.floor(ms));
  return (BigInt(rounded) * 1_000_000n).toString();
}

export function nowUnixNs(nowMs = Date.now()): string {
  return nsFromNonNegativeMs(nowMs);
}

export function presetRange(
  preset: TimePreset,
  nowMs = Date.now(),
): { fromUnixNs: string; toUnixNs: string } {
  if (preset === 'all') {
    return { fromUnixNs: '', toUnixNs: '' };
  }
  const duration = PRESET_DURATIONS_MS[preset];
  const alignedNowMs = Math.floor(nowMs / 1000) * 1000;
  return {
    fromUnixNs: nsFromNonNegativeMs(alignedNowMs - duration),
    toUnixNs: nsFromNonNegativeMs(alignedNowMs),
  };
}

export function utcInputToNs(value: string): string | null {
  const trimmed = value.trim();
  if (!trimmed) {
    return '';
  }
  const match = /^(\d{4})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2})(?::(\d{2}))?(?:\s+UTC)?$/i.exec(
    trimmed,
  );
  if (!match) {
    return null;
  }
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = Number(match[3]);
  const hour = Number(match[4]);
  const minute = Number(match[5]);
  const second = match[6] === undefined ? 0 : Number(match[6]);
  if (month < 1 || month > 12 || day < 1 || day > 31 || hour > 23 || minute > 59 || second > 59) {
    return null;
  }
  const date = new Date(0);
  date.setUTCFullYear(year, month - 1, day);
  date.setUTCHours(hour, minute, second, 0);
  if (
    date.getUTCFullYear() !== year ||
    date.getUTCMonth() !== month - 1 ||
    date.getUTCDate() !== day ||
    date.getUTCHours() !== hour ||
    date.getUTCMinutes() !== minute ||
    date.getUTCSeconds() !== second
  ) {
    return null;
  }
  const ms = date.getTime();
  if (!Number.isFinite(ms) || ms < 0) {
    return null;
  }
  return nsFromNonNegativeMs(ms);
}

export function nsToUtcInput(value: string): string {
  if (!/^\d+$/.test(value)) {
    return '';
  }
  let ns: bigint;
  try {
    ns = BigInt(value);
  } catch {
    return '';
  }
  const ms = ns / 1_000_000n;
  const msNumber = Number(ms);
  if (!Number.isSafeInteger(msNumber)) {
    return '';
  }
  const date = new Date(msNumber);
  if (Number.isNaN(date.getTime())) {
    return '';
  }
  return date.toISOString().slice(0, 19);
}

export function formatUtcTime(iso: string): string {
  if (!iso) {
    return 'Unknown time';
  }
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return iso;
  }
  return date.toISOString().replace('T', ' ').replace(/\.\d+Z$/, 'Z');
}

export function formatUtcTimestampFull(iso: string): string {
  if (!iso) {
    return 'Unknown time';
  }
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) {
    return iso;
  }
  const match = /^(\d{4}-\d{2}-\d{2})T(\d{2}:\d{2}:\d{2}(?:\.\d+)?)Z$/.exec(iso);
  if (match) {
    return `${match[1]} ${match[2]} UTC`;
  }
  return iso.replace('T', ' ').replace(/Z$/, ' UTC');
}
