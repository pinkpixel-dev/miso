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
