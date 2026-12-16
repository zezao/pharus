import { describe, expect, it } from 'vitest';
import {
  buildFrameDetailHash,
  buildFramesHash,
  buildLatestHash,
  parseHash,
} from './url';
import {
  formatUtcTime,
  formatUtcTimestampFull,
  nsToUtcInput,
  presetRange,
  utcInputToNs,
} from './time';

describe('hash routing and URL filter state', () => {
  it('parses default and detailed frame routes', () => {
    expect(parseHash('')).toEqual({
      name: 'frames',
      state: {
        filters: {
          camera: '',
          label: '',
          fromUnixNs: '',
          toUnixNs: '',
          limit: 48,
          sort: 'newest',
        },
        cursor: null,
      },
    });
    expect(parseHash('#/')).toEqual(parseHash(''));
    const parsed = parseHash(
      '#/frames?camera=cam0&label=person&from_unix_ns=100&to_unix_ns=200&limit=10&cursor=v1.abc',
    );
    expect(parsed).toEqual({
      name: 'frames',
      state: {
        filters: {
          camera: 'cam0',
          label: 'person',
          fromUnixNs: '100',
          toUnixNs: '200',
          limit: 10,
          sort: 'newest',
        },
        cursor: 'v1.abc',
      },
    });
    expect(parseHash('#/frames/42')).toEqual({
      name: 'frame-detail',
      id: 42,
      state: {
        filters: {
          camera: '',
          label: '',
          fromUnixNs: '',
          toUnixNs: '',
          limit: 48,
          sort: 'newest',
        },
        cursor: null,
      },
    });
    expect(parseHash('#/frames/42?camera=cam0&sort=oldest&limit=10&cursor=v1.abc')).toEqual({
      name: 'frame-detail',
      id: 42,
      state: {
        filters: {
          camera: 'cam0',
          label: '',
          fromUnixNs: '',
          toUnixNs: '',
          limit: 10,
          sort: 'oldest',
        },
        cursor: 'v1.abc',
      },
    });
    expect(parseHash('#/frames/0')).toMatchObject({ name: 'not-found' });
    expect(parseHash('#/frames/abc')).toMatchObject({ name: 'not-found' });
    expect(parseHash('#/latest?camera=cam0&label=car')).toEqual({
      name: 'latest',
      state: { filters: { camera: 'cam0', label: 'car' } },
    });
    expect(parseHash('#/config')).toEqual({ name: 'config' });
    expect(parseHash('#/missing')).toMatchObject({ name: 'not-found' });
  });

  it('round-trips frame filters, cursor, latest filters, and detail links', () => {
    const hash = buildFramesHash({
      filters: {
        camera: 'cam0',
        label: 'person',
        fromUnixNs: '1700000000000000000',
        toUnixNs: '1700000001000000000',
        limit: 25,
        sort: 'newest',
      },
      cursor: 'v1.next',
    });
    expect(hash).toBe(
      '#/frames?camera=cam0&label=person&from_unix_ns=1700000000000000000&to_unix_ns=1700000001000000000&limit=25&cursor=v1.next',
    );
    expect(parseHash(hash)).toEqual({
      name: 'frames',
      state: {
        filters: {
          camera: 'cam0',
          label: 'person',
          fromUnixNs: '1700000000000000000',
          toUnixNs: '1700000001000000000',
          limit: 25,
          sort: 'newest',
        },
        cursor: 'v1.next',
      },
    });
    expect(
      buildFramesHash({
        filters: {
          camera: '',
          label: '',
          fromUnixNs: '',
          toUnixNs: '',
          limit: 48,
          sort: 'newest',
        },
        cursor: null,
      }),
    ).toBe('#/frames');
    expect(
      buildFramesHash({
        filters: {
          camera: 'cam0',
          label: '',
          fromUnixNs: '',
          toUnixNs: '',
          limit: 48,
          sort: 'oldest',
        },
        cursor: null,
      }),
    ).toBe('#/frames?camera=cam0&sort=oldest');
    expect(buildLatestHash({ camera: 'cam1', label: '' })).toBe('#/latest?camera=cam1');
    expect(buildLatestHash({ camera: '', label: 'car' })).toBe('#/latest?label=car');
    expect(buildFrameDetailHash(7)).toBe('#/frames/7');
    expect(
      buildFrameDetailHash(7, {
        filters: {
          camera: 'cam0',
          label: 'person',
          fromUnixNs: '',
          toUnixNs: '',
          limit: 10,
          sort: 'oldest',
        },
        cursor: 'v1.next',
      }),
    ).toBe('#/frames/7?camera=cam0&label=person&limit=10&sort=oldest&cursor=v1.next');
  });

  it('converts UTC inputs and presets using nanosecond strings', () => {
    expect(utcInputToNs('2023-11-14T22:13:20')).toBe('1700000000000000000');
    expect(utcInputToNs('2023-11-14 22:13:20 UTC')).toBe('1700000000000000000');
    expect(utcInputToNs('2023-11-14 22:13:20')).toBe('1700000000000000000');
    expect(nsToUtcInput('1700000000000000000')).toBe('2023-11-14T22:13:20');
    expect(utcInputToNs('')).toBe('');
    expect(utcInputToNs('not-a-date')).toBeNull();
    expect(utcInputToNs('2023-02-30T00:00:00')).toBeNull();
    expect(utcInputToNs('2023-11-14 22:13:20 PST')).toBeNull();
    const preset = presetRange('1h', 1_700_000_000_000);
    expect(BigInt(preset.toUnixNs) - BigInt(preset.fromUnixNs)).toBe(3_600_000_000_000n);
    expect(presetRange('all')).toEqual({ fromUnixNs: '', toUnixNs: '' });
    expect(formatUtcTime('2023-11-14T22:13:20.000000000Z')).toBe('2023-11-14 22:13:20Z');
    expect(formatUtcTimestampFull('2023-11-14T22:13:20.000000000Z')).toBe(
      '2023-11-14 22:13:20.000000000 UTC',
    );
    expect(formatUtcTimestampFull('not-a-date')).toBe('not-a-date');
  });
});
