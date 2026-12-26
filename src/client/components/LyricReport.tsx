import type { LyricReview } from '../../shared/types.ts';

function outcome(edit: NonNullable<LyricReview['repairs']>[number]) {
  if (edit.status === 'failed') return 'Repair failed, original kept';
  if (edit.status === 'rejected') return 'Original kept';
  if (edit.alternateFrom !== undefined) return `Recovered from alternate take at ${edit.alternateFrom.toFixed(2)} s`;
  if (edit.method === 'retake') return 'Saved a new verse take';
  if (edit.method === 'center') return 'Reduced the extra vocal in the stereo mix';
  if (edit.lineFrom !== undefined) return `Restored a matching line from ${edit.lineFrom.toFixed(2)} s`;
  if (edit.chorusFrom !== undefined) return `Reused matching chorus from ${edit.chorusFrom.toFixed(2)} s`;
  return edit.backingOnly ? 'Repainted the extra copy with backing only' : 'Repaint saved';
}

function noRepair(review: LyricReview, edits: number) {
  if (!edits) return 'No repair needed.';
  if (review.verseOnly) return 'No fully skipped verse line could be isolated. Audio unchanged.';
  if (review.quick) return 'No suitable quick edit. Try another take or Recover verse lines in Remix.';
  if (review.missingOnly) return 'No reliable missing-word edit found. Audio unchanged.';
  if (review.finalOnly) return 'No final chorus edit to apply. Audio unchanged.';
  if (review.repeatsOnly) return 'No extra repeat could be targeted. Audio unchanged.';
  return 'Could not locate a reliable section to repaint. Audio unchanged.';
}

function repairHeading(review: LyricReview) {
  if (review.verseOnly) return 'Verse recovery · full-song scores';
  if (review.quick) return 'Quick repair';
  if (review.missingOnly) return 'Missing words only · full-song scores';
  if (review.finalOnly) return 'Final chorus repair · full-song scores';
  if (review.repeatsOnly) return 'Extra repeats only · full-song scores';
  return 'Automatic repaint';
}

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
        The transcript includes {score.substitutions} possible substitutions. Singing can be hard to transcribe. Listen before changing the lyrics.
      </p>
      {review.before && review.repairs && (
        <div className="mt-2">
          <h4 className="font-semibold">
            {repairHeading(review)}
          </h4>
          <p>
            Before → saved · {review.before.edits} → {score.edits} word edits · {review.before.missing} → {score.missing} missing · {review.before.repeated} → {score.repeated} repeated
          </p>
          {review.repairs.length === 0 && <p>{noRepair(review, score.edits)}</p>}
          {review.repairs.map((edit) => (
            <p key={edit.start} className="mt-1">
              {edit.finalChorus && 'Final chorus · '}
              {edit.firstLine === edit.lastLine ? `Line ${edit.firstLine}` : `Lines ${edit.firstLine}–${edit.lastLine}`}
              {' · '}{edit.start.toFixed(2)}–{edit.end.toFixed(2)} s · {outcome(edit)}
              {edit.elapsedMs !== undefined && ` · ${(edit.elapsedMs / 1000).toFixed(1)} s processing`}
            </p>
          ))}
        </div>
      )}
      {!review.source && review.takes.map((candidate, index) => (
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
