import { describe, it, expect } from 'vitest';
import { normalizeTags, addTag, removeTag, TAGS_MAX_PER_RUN, TAGS_MAX_LEN } from './tags';

describe('normalizeTags', () => {
  it('trims, drops empty, dedupes preserving order', () => {
    expect(normalizeTags(['  a ', '', 'b', 'a'])).toEqual(['a', 'b']);
  });

  it('is case-sensitive', () => {
    expect(normalizeTags(['BERT', 'bert'])).toEqual(['BERT', 'bert']);
  });

  it('tolerates null/undefined entries and null input', () => {
    expect(normalizeTags([null, 'a', undefined, 'b'])).toEqual(['a', 'b']);
    expect(normalizeTags(null)).toEqual([]);
    expect(normalizeTags(undefined)).toEqual([]);
  });

  it('silently drops over-long tags (server enforces 400)', () => {
    expect(normalizeTags(['x'.repeat(TAGS_MAX_LEN + 1), 'ok'])).toEqual(['ok']);
    expect(normalizeTags(['x'.repeat(TAGS_MAX_LEN)])).toHaveLength(1);
  });

  it('caps at 20 tags', () => {
    expect(normalizeTags(Array.from({ length: 25 }, (_, i) => `t${i}`))).toHaveLength(
      TAGS_MAX_PER_RUN,
    );
  });
});

describe('addTag', () => {
  it('appends trimmed tag', () => {
    expect(addTag(['a'], ' b ')).toEqual(['a', 'b']);
  });

  it('ignores empty and duplicates', () => {
    const tags = ['a'];
    expect(addTag(tags, '  ')).toBe(tags);
    expect(addTag(tags, 'a')).toBe(tags);
  });

  it('no-ops at cap returning original reference', () => {
    const full = Array.from({ length: TAGS_MAX_PER_RUN }, (_, i) => `t${i}`);
    expect(addTag(full, 'new')).toBe(full);
  });
});

describe('removeTag', () => {
  it('removes only the target tag', () => {
    expect(removeTag(['a', 'b', 'c'], 'b')).toEqual(['a', 'c']);
  });

  it('returns equal array when tag absent', () => {
    expect(removeTag(['a'], 'zzz')).toEqual(['a']);
  });
});
