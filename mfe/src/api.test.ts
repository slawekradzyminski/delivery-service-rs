import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { formatTime } from './api';
import { bugOn } from './bugMode';

const AT = '2026-12-01T10:01:00Z';
const mode = globalThis as { __DELIVERY_BUG_MODE__?: unknown };

beforeEach(() => {
  vi.stubEnv('TZ', 'Europe/Warsaw');
});

afterEach(() => {
  delete mode.__DELIVERY_BUG_MODE__;
  vi.unstubAllEnvs();
});

describe('bug mode', () => {
  it('is off unless remote.js switches it on', () => {
    expect(bugOn('B49')).toBe(false);
    mode.__DELIVERY_BUG_MODE__ = 'true';
    expect(bugOn('B49')).toBe(false);
    mode.__DELIVERY_BUG_MODE__ = true;
    expect(bugOn('B49')).toBe(true);
  });

  it('formats times in UTC when off', () => {
    expect(formatTime(AT)).toContain('10:01');
    expect(formatTime(AT)).toMatch(/ UTC$/);
    expect(formatTime(null)).toBe('');
    expect(formatTime('soon')).toBe('soon');
  });

  it('B49', () => {
    mode.__DELIVERY_BUG_MODE__ = true;
    expect(formatTime(AT)).toContain('11:01');
    expect(formatTime(AT)).toMatch(/ UTC$/);
  });
});
