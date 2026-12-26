/**
 * Conservative starting point for an ACE-Step vocal, never a submission
 * constraint. Budget four seconds per sung line or 72 words per minute,
 * whichever is longer, and leave 15 seconds for instrumental passages.
 */
export function lyricTiming(lyrics: string): { lines: number; seconds: number } | undefined {
  let lines = 0;
  let words = 0;
  let chorusLines = 0;
  let chorusWords = 0;
  let inChorus = false;
  for (const raw of lyrics.split('\n')) {
    const line = raw.trim();
    if (!line) continue;
    if (line.startsWith('[') && line.endsWith(']')) {
      const cue = line.toLowerCase();
      inChorus = cue === '[chorus]';
      if (inChorus) {
        chorusLines = 0;
        chorusWords = 0;
      } else if (cue === '[repeat chorus]') {
        lines += chorusLines;
        words += chorusWords;
      }
      continue;
    }
    const count = line.split(/\s+/u).length;
    lines++;
    words += count;
    if (inChorus) {
      chorusLines++;
      chorusWords += count;
    }
  }
  if (lines === 0) return undefined;
  return { lines, seconds: 15 + Math.ceil(Math.max(lines * 4, words * 60 / 72)) };
}
