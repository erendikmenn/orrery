import { useEffect, useMemo, useRef, useState } from "react";

import { type Moment, type Timeline, dwellMs, timelineOf } from "./playback.ts";
import type { StepRow } from "./trace-model.ts";

export type Playback = {
  timeline: Timeline;
  /** The place in `timeline.moments` on show; null when nothing is played: the trace as read. */
  at: number | null;
  moment: Moment | null;
  playing: boolean;
  /** Plays on from here, or from the start when there is nothing left. */
  play: () => void;
  pause: () => void;
  seek: (at: number) => void;
  /** Back to the trace as read. */
  leave: () => void;
};

/** How long the place must stay before its step is opened: a drag passes over many. */
const REST_MS = 150;

/**
 * Plays a trace back: what started and ended, one thing at a time, in the order it
 * happened. `onRest` is told the step on show once the place comes to rest on it, and not
 * while it plays: following every step would read each of them from the server.
 */
export function usePlayback(rows: StepRow[], onRest: (row: number) => void): Playback {
  const timeline = useMemo(() => timelineOf(rows), [rows]);
  const [place, setPlace] = useState<number | null>(null);
  const [playing, setPlaying] = useState(false);
  const { moments } = timeline;
  const at = place === null || moments.length === 0 ? null : Math.min(place, moments.length - 1);

  const tellRest = useRef(onRest);
  useEffect(() => {
    tellRest.current = onRest;
  });
  /** The place already told, so that a poll does not take the panel back to it. */
  const told = useRef<number | null>(null);

  useEffect(() => {
    if (at === null || playing) {
      told.current = null;
    }
    if (at === null || (!playing && told.current === at)) {
      return undefined;
    }
    const timer = setTimeout(
      () => {
        if (!playing) {
          told.current = at;
          tellRest.current((moments[at] as Moment).row);
        } else if (at + 1 < moments.length) {
          setPlace(at + 1);
        } else {
          setPlaying(false);
        }
      },
      playing ? dwellMs(moments.length) : REST_MS,
    );
    return () => clearTimeout(timer);
  }, [playing, at, moments]);

  return {
    timeline,
    at,
    moment: at === null ? null : (moments[at] as Moment),
    playing,
    play: () => {
      if (moments.length > 0) {
        setPlace(at === null || at + 1 >= moments.length ? 0 : at);
        setPlaying(true);
      }
    },
    pause: () => setPlaying(false),
    seek: (next) => {
      setPlaying(false);
      setPlace(Math.min(Math.max(next, 0), moments.length - 1));
    },
    leave: () => {
      setPlaying(false);
      setPlace(null);
    },
  };
}
