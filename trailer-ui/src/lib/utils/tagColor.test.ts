import { describe, it, expect } from 'vitest';
import { tagHue, tagChipStyle } from './tagColor';

describe('tagHue', () => {
  it('is deterministic for the same tag', () => {
    expect(tagHue('baseline')).toBe(tagHue('baseline'));
    expect(tagHue('baseline')).toBe(tagHue('baseline'));
  });

  it('returns values in [0, 360)', () => {
    for (const tag of ['a', 'baseline', 'paper', 'GPU-a100', '标签']) {
      const h = tagHue(tag);
      expect(h).toBeGreaterThanOrEqual(0);
      expect(h).toBeLessThan(360);
      expect(Number.isInteger(h)).toBe(true);
    }
  });

  it('differs across distinct tags (hash spread)', () => {
    const hues = new Set(['a', 'b', 'c', 'd', 'e', 'f'].map(tagHue));
    expect(hues.size).toBeGreaterThan(1);
  });

  it('handles non-ascii (中文) tags deterministically', () => {
    expect(tagHue('基线')).toBe(tagHue('基线'));
  });
});

describe('tagChipStyle', () => {
  it('emits a --tag-h custom property matching tagHue', () => {
    const style = tagChipStyle('baseline');
    expect(style).toBe(`--tag-h: ${tagHue('baseline')};`);
    expect(style).toMatch(/^--tag-h: \d+;$/);
  });
});
