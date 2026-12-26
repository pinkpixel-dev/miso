import type { LyricReview } from '../../shared/types.ts';

export function LyricReport({ review, lyrics }: { review: LyricReview; lyrics: string }) {
  const take = review.takes[review.selected];
  if (!take) return null;
  const lines = lyrics.split(/\r?\n/);
  const { score } = take;
  return (
    <details className="mt-2 break-words text-sm text-ink-muted">
      <summary className="cursor-pointer text-accent">
        Lyric check · {score.missing} possibly missing · {score.repeated} possibly repeated words
      </summary>
      <p className="mt-2">
        The automatic transcript differs from the {score.words} written words by {score.edits} edits.
        Singing can be hard to transcribe. Listen before changing the lyrics.
      </p>
      {review.takes.map((candidate, index) => (
        <p className="mt-1" key={index}>
          {index === review.selected ? 'Saved' : 'Alternate'} · {candidate.guide === 'ordered'
            ? 'Word timing' : candidate.timing ? `Line timing ${candidate.timing}` : 'Free timing'}
          {' · '}{candidate.score.missing} missing · {candidate.score.extra} extra · {candidate.score.substitutions} changed
        </p>
      ))}
      {review.retryFailed && <p className="text-warn">The alternate take failed. The first take was saved.</p>}
      {score.missingWords && score.missingWords.length > 0 && (
        <>
          <h4 className="mt-2 font-semibold">Words missing from the transcript</h4>
          <p>{score.missingWords.join(' · ')}</p>
        </>
      )}
      {score.missingLines.length > 0 && (
        <>
          <h4 className="mt-2 font-semibold">Check these lines for missing words</h4>
          <ul>
            {score.missingLines.map((n) => <li key={n}>{n}. {lines[n - 1]}</li>)}
          </ul>
        </>
      )}
      {score.repeatedPhrases.length > 0 && (
        <>
          <h4 className="mt-2 font-semibold">Possible extra repeats</h4>
          <p>{score.repeatedPhrases.join(' · ')}</p>
        </>
      )}
      <h4 className="mt-2 font-semibold">Automatic transcript</h4>
      <p>{review.transcript.trim() || 'No words detected.'}</p>
    </details>
  );
}
