import type { JsonLine } from "../api/json-lossless.ts";
import type { TraceModel } from "../features/trace/trace-model.ts";
import {
  type DecodedFeedback,
  type DecodedRun,
  decodeFeedback as decodeFeedbackHere,
  decodeFullPayload,
  decodeRun as decodeRunHere,
  decodeTrace as decodeTraceHere,
} from "./decoders.ts";

type Kind = "run" | "payload" | "trace" | "feedback";

type Waiting = {
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  kind: Kind;
  text: string;
};

const here: Record<Kind, (text: string) => unknown> = {
  run: decodeRunHere,
  payload: decodeFullPayload,
  trace: decodeTraceHere,
  feedback: decodeFeedbackHere,
};

/** Undefined until first asked for; null when no worker can run here. */
let worker: Worker | null | undefined;
let nextId = 1;
const waiting = new Map<number, Waiting>();

/**
 * A worker that cannot start (a test, a browser without module workers, a stale asset)
 * must not cost the page its data: what it was asked for is decoded here instead.
 */
function fallBack(): void {
  worker = null;
  const pending = [...waiting.values()];
  waiting.clear();
  for (const { resolve, reject, kind, text } of pending) {
    try {
      resolve(here[kind](text));
    } catch (error) {
      reject(error as Error);
    }
  }
}

function startWorker(): Worker | null {
  if (typeof Worker !== "function") {
    return null;
  }
  try {
    const started = new Worker(new URL("./decode.worker.ts", import.meta.url), { type: "module" });
    started.onmessage = ({
      data,
    }: MessageEvent<{ id: number; result?: unknown; error?: string }>) => {
      const entry = waiting.get(data.id);
      if (!entry) {
        return;
      }
      waiting.delete(data.id);
      if (data.error === undefined) {
        entry.resolve(data.result);
      } else {
        entry.reject(new Error(data.error));
      }
    };
    started.onerror = fallBack;
    return started;
  } catch {
    return null;
  }
}

function decodeOffThread<Result>(kind: Kind, text: string): Promise<Result> {
  if (worker === undefined) {
    worker = startWorker();
  }
  if (worker === null) {
    return Promise.resolve(here[kind](text) as Result);
  }
  const id = nextId;
  nextId += 1;
  const active = worker;
  return new Promise<Result>((resolve, reject) => {
    waiting.set(id, { resolve: resolve as (value: unknown) => void, reject, kind, text });
    active.postMessage({ id, kind, text });
  });
}

export const decodeRun = (text: string): Promise<DecodedRun> => decodeOffThread("run", text);

export const decodePayload = (text: string): Promise<JsonLine[]> =>
  decodeOffThread("payload", text);

export const decodeFeedback = (text: string): Promise<DecodedFeedback> =>
  decodeOffThread("feedback", text);

/** About 2,000 runs (docs/ui.md section 7.4): a body this long is not worth blocking on. */
const TRACE_WORKER_ABOVE_CHARS = 1_000_000;

export function decodeTrace(text: string): Promise<TraceModel> {
  return text.length > TRACE_WORKER_ABOVE_CHARS
    ? decodeOffThread("trace", text)
    : Promise.resolve(decodeTraceHere(text));
}
