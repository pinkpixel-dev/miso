import { describe, expect, it } from 'vitest';
import { lyricTiming } from './lyricTiming.ts';

describe('ACE-Step lyric pacing', () => {
  it('skips section headings and empty or instrumental input', () => {
    expect(lyricTiming('  ')).toBeUndefined();
    expect(lyricTiming('[Instrumental]\n\n[Outro]')).toBeUndefined();
  });

  it('counts explicit repeats of the latest supplied chorus', () => {
    expect(lyricTiming('[Chorus]\r\na\nb\n[Verse]\nc\n[Repeat Chorus]')).toEqual({ lines: 5, seconds: 35 });
    expect(lyricTiming('[Chorus]\na\nb\n[Chorus]\nc\n[repeat chorus]')?.lines).toBe(4);
  });

  it('allows more time for dense lines and identifies material over the cap', () => {
    expect(lyricTiming('word '.repeat(68))?.seconds).toBe(72);
    expect(lyricTiming('line\n'.repeat(75))?.seconds).toBeGreaterThan(300);
  });
});
