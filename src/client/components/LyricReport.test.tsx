import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it } from 'vitest';
import type { LyricReview } from '../../shared/types.ts';
import { LyricReport } from './LyricReport.tsx';

const report: LyricReview = {
  selected: 1,
  transcript: 'Come home, come home',
  retryFailed: false,
  takes: [
    { guide: 'lines', timing: 1, penalty: 10,
      score: { words: 5, missing: 5, edits: 5, extra: 0, repeated: 0, substitutions: 0,
        missingLines: [2, 3], missingWords: ['please', 'come', 'home', 'this', 'year'], repeatedPhrases: [] } },
    { guide: 'ordered', timing: 0, penalty: 6,
      score: { words: 5, missing: 1, edits: 3, extra: 0, repeated: 2, substitutions: 2,
        missingLines: [2], missingWords: ['please'], repeatedPhrases: ['come home'] } },
  ],
};

it('shows the selected transcription, its suspected skips and extra repetitions', () => {
  const html = renderToStaticMarkup(
    <LyricReport review={report} lyrics={'[Verse]\r\nPlease come home\r\nThis year'} />,
  );
  expect(html).toContain('Saved · Word timing');
  expect(html).toContain('Alternate · Line timing 1');
  expect(html).toContain('2. Please come home');
  expect(html).not.toContain('3. This year');
  expect(html).toContain('Possible extra repeats');
  expect(html).toContain('Come home, come home');
});

it('makes a failed alternate visible without losing the initial review', () => {
  const html = renderToStaticMarkup(
    <LyricReport review={{ ...report, selected: 0, retryFailed: true, takes: report.takes.slice(0, 1) }} lyrics="" />,
  );
  expect(html).toContain('The first take was saved');
  expect(html).toContain('Saved · Line timing 1');
});

it('reports saved and rolled-back edits with their locations in the song', () => {
  const html = renderToStaticMarkup(<LyricReport lyrics="Song" review={{
    ...report,
    source: true,
    before: { edits: 9, missing: 4, repeated: 3 },
    repairs: [
      { start: 122.03, end: 142.3425, firstLine: 44, lastLine: 47, finalChorus: true, before: 16, after: 6, status: 'accepted' },
      { start: 11, end: 17, firstLine: 4, lastLine: 4, finalChorus: false, before: 6, after: 9, status: 'rejected' },
      { start: 30, end: 33, firstLine: 9, lastLine: 9, finalChorus: false, before: 6, status: 'failed' },
    ],
  }} />);
  expect(html).toContain('Final chorus · Lines 44–47');
  expect(html).toContain('122.03–142.34 s · Repaint saved');
  expect(html).toContain('Line 4 · 11.00–17.00 s · Original kept');
  expect(html).toContain('Repair failed, original kept');
  expect(html).toContain('9 → 3 word edits');
  expect(html).not.toContain('Alternate');
});

it('distinguishes an unreliable alignment from a clean take', () => {
  const review = { ...report, before: report.takes[1]!.score, repairs: [] };
  const html = renderToStaticMarkup(<LyricReport lyrics="Song" review={review} />);
  expect(html).toContain('Could not locate a reliable section');
  expect(html).not.toContain('No repair needed');
});

it('distinguishes a verified earlier chorus from a neural repaint', () => {
  const html = renderToStaticMarkup(<LyricReport lyrics="Song" review={{
    ...report, finalOnly: true, before: report.takes[0]!.score,
    repairs: [{ start: 121, end: 138, firstLine: 41, lastLine: 44, finalChorus: true, before: 32,
      after: 12, status: 'accepted', chorusFrom: 31.06 }],
  }} />);
  expect(html).toContain('Final chorus repair');
  expect(html).toContain('Reused matching chorus from 31.06 s');
  expect(html).not.toContain('Repaint saved');
});

it('labels backing-only repairs separately from re-sung lines', () => {
  const html = renderToStaticMarkup(<LyricReport lyrics="Song" review={{
    ...report, repeatsOnly: true, before: report.takes[0]!.score,
    repairs: [{ start: 15.11, end: 17.91, firstLine: 5, lastLine: 5, finalChorus: false, before: 12,
      after: 3, status: 'accepted', backingOnly: true }],
  }} />);
  expect(html).toContain('Extra repeats only');
  expect(html).toContain('Repainted the extra copy with backing only');
});

it('identifies fast repairs, the exact restored line and per-edit time', () => {
  const html = renderToStaticMarkup(<LyricReport lyrics="Song" review={{
    ...report, quick: true, before: report.takes[0]!.score,
    repairs: [
      { start: 15, end: 18, firstLine: 5, lastLine: 5, finalChorus: false, before: 25, after: 18,
        status: 'accepted', method: 'center', elapsedMs: 2320 },
      { start: 98, end: 102, firstLine: 35, lastLine: 35, finalChorus: false, before: 18, after: 6,
        status: 'accepted', method: 'reuse', lineFrom: 45.36 },
    ],
  }} />);
  expect(html).toContain('Quick repair');
  expect(html).toContain('Reduced the extra vocal in the stereo mix · 2.3 s processing');
  expect(html).toContain('Line 35 · 98.00–102.00 s · Restored a matching line from 45.36 s');
  expect(html).not.toContain('Repaint saved');
});

it('reports missing-word scope even when no safe edit was found', () => {
  const html = renderToStaticMarkup(<LyricReport lyrics="Song" review={{
    ...report, missingOnly: true, before: report.takes[0]!.score, repairs: [],
  }} />);
  expect(html).toContain('Missing words only');
  expect(html).toContain('No reliable missing-word edit found');
});

it('shows alternate source time and distinguishes an independent verse take', () => {
  const html = renderToStaticMarkup(<LyricReport lyrics="Song" review={{
    ...report, source: true, verseOnly: true, before: report.takes[0]!.score,
    repairs: [
      { start: 26.04, end: 32.77, firstLine: 10, lastLine: 11, finalChorus: false,
        before: 25, after: 11, status: 'accepted', method: 'alternate', alternateFrom: 24.836 },
      { start: 48, end: 55, firstLine: 18, lastLine: 19, finalChorus: false,
        before: 11, after: 6, status: 'accepted', method: 'retake' },
    ],
  }} />);
  expect(html).toContain('Verse recovery');
  expect(html).toContain('Recovered from alternate take at 24.84 s');
  expect(html).toContain('Saved a new verse take');
  expect(html).toContain('2 possible substitutions');
  expect(html).not.toContain('Repaint saved');
});
