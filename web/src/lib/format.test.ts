import { describe, expect, it } from 'vitest';
import { bytes, parseBytes, ratio } from './format';

describe('format', () => {
  it('formats decimal bytes', () => {
    expect(bytes(0)).toBe('0 B');
    expect(bytes(999)).toBe('999 B');
    expect(bytes(1500)).toBe('1.50 KB');
    expect(bytes(10_000_000_000)).toBe('10.0 GB');
    expect(bytes(123_000_000)).toBe('123 MB');
  });
  it('parses sizes', () => {
    expect(parseBytes('10 GB')).toBe(10_000_000_000);
    expect(parseBytes('1.5tb')).toBe(1_500_000_000_000);
    expect(parseBytes('8 MiB')).toBe(8 * 1024 * 1024);
    expect(parseBytes('42')).toBe(42);
    expect(parseBytes('lots')).toBeNull();
  });
  it('clamps ratio', () => {
    expect(ratio(5, 10)).toBe(0.5);
    expect(ratio(20, 10)).toBe(1);
    expect(ratio(0, 0)).toBe(0);
  });
});
