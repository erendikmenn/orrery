// A group here is a named place, and a fieldset would be a part of a form.
// oxlint-disable jsx-a11y/prefer-tag-over-role
import { type CSSProperties, useRef } from "react";

import { Button } from "../../design/button.tsx";
import { MonoValue } from "../../design/values.tsx";
import type { Playback } from "./use-playback.ts";
import type { TraceModel } from "./trace-model.ts";
import type { StepGist } from "./use-trace.ts";

/** What the moment on show was, in words. */
function told(
  trace: TraceModel,
  playback: Playback,
  gists: ReadonlyMap<string, StepGist> | undefined,
): { time: string; name: string; verb: string; text: string | null; failed: boolean } | null {
  const { moment } = playback;
  const row = moment === null ? undefined : trace.rows[moment.row];
  if (moment === null || row === undefined) {
    return null;
  }
  const gist = gists?.get(row.id);
  const failed = moment.kind === "end" && row.status === "error";
  return {
    time: `${((moment.atMs - trace.axisStartMs) / 1000).toFixed(2)} s`,
    name: row.name ?? "unnamed",
    verb: moment.kind === "start" ? "started" : failed ? "failed" : "returned",
    text: (moment.kind === "start" ? gist?.input : failed ? gist?.error : gist?.output) ?? null,
    failed,
  };
}

/** Plays the trace through its flow and its waterfall. docs/ui.md section 7.4. */
export function PlaybackBar({
  trace,
  playback,
  gists,
}: {
  trace: TraceModel;
  playback: Playback;
  gists: ReadonlyMap<string, StepGist> | undefined;
}) {
  const { at, playing, timeline } = playback;
  const last = timeline.moments.length - 1;
  const playButton = useRef<HTMLButtonElement>(null);
  const now = told(trace, playback, gists);
  const said = now === null ? "" : `${now.time}: ${now.name} ${now.verb}`;
  const origin = trace.rows.findIndex((row) => row.id === trace.originId);
  const failure = origin < 0 ? Infinity : (timeline.endAt[origin] as number);

  return (
    <div
      role="group"
      aria-label="Playback"
      className="flex flex-none flex-col gap-0.5 border-y border-line bg-panel px-3 py-1"
    >
      <div className="flex flex-wrap items-center gap-x-1">
        <Button
          ref={playButton}
          strong
          className="w-20"
          onClick={() => (playing ? playback.pause() : playback.play())}
        >
          {playing ? "Pause" : at === null ? "Replay" : "Play"}
        </Button>
        <Button waiting={at === null || at <= 0} onClick={() => playback.seek((at ?? 0) - 1)}>
          Back
        </Button>
        <Button waiting={at !== null && at >= last} onClick={() => playback.seek((at ?? -1) + 1)}>
          Next
        </Button>
        <input
          type="range"
          aria-label="Moment"
          min={0}
          max={Math.max(last, 0)}
          value={at ?? last}
          aria-valuetext={now === null ? "The whole trace" : said}
          onChange={(event) => playback.seek(Number(event.target.value))}
          className="scrubber mx-1 h-11 min-w-32 flex-1"
          style={{ "--at": `${last <= 0 ? 100 : ((at ?? last) / last) * 100}%` } as CSSProperties}
        />
        {Number.isFinite(failure) ? (
          <Button className="text-accent" onClick={() => playback.seek(failure)}>
            Go to the failure
          </Button>
        ) : null}
        {at === null ? null : (
          <Button
            onClick={() => {
              // This goes away once pressed, so the keyboard waits on Replay.
              playButton.current?.focus();
              playback.leave();
            }}
          >
            Show all
          </Button>
        )}
      </div>
      <p className="flex h-6 min-w-0 items-center gap-2 px-2.5">
        {now === null ? (
          <span className="truncate text-muted">
            Replay shows how the request moved, one step at a time.
          </span>
        ) : (
          <>
            <span className="flex-none">
              <MonoValue>{now.time}</MonoValue>
            </span>
            <span className={`flex-none font-medium ${now.failed ? "text-accent" : "text-mark"}`}>
              {now.name} {now.verb}
            </span>
            <span className="min-w-0 truncate text-muted" title={now.text ?? undefined}>
              {now.text}
            </span>
          </>
        )}
      </p>
      {/* A moment is read out when the place rests on it, not while everything goes by. */}
      <output className="sr-only">{playing ? null : said}</output>
    </div>
  );
}
