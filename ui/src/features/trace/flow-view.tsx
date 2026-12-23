// A group here is a named place, and a fieldset would be a part of a form.
// oxlint-disable jsx-a11y/prefer-tag-over-role
import { Link } from "@tanstack/react-router";
import {
  type ReactNode,
  memo,
  useCallback,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { Button } from "../../design/button.tsx";
import { formatDuration } from "../../design/format.ts";
import { statusOf } from "../../design/status-text.tsx";
import {
  type Box,
  HEAD_HEIGHT,
  type PlacedEdge,
  type PlacedEnd,
  type PlacedNode,
  canOpen,
  layoutFlow,
} from "./flow-layout.ts";
import { type FlowGraph, type FlowNode, openedAtFirst } from "./flow-model.ts";
import { type CallState, type Timeline, callState } from "./playback.ts";
import type { StepRow, TraceModel } from "./trace-model.ts";
import type { Playback } from "./use-playback.ts";
import type { StepGist } from "./use-trace.ts";
import type { Verdict } from "./verdict.ts";

const PADDING = 20;
const TOP = 44;
/** The smallest the picture is drawn by itself: below it the words are too small to read. */
const READABLE = 0.85;
const SMALLEST = 0.2;

type Owner = { workspaceId: string; traceId: string };
type Gists = ReadonlyMap<string, StepGist> | undefined;
type Verdicts = ReadonlyMap<string, Verdict>;

/** How a node stands at the moment on show, and which of its calls says so. */
type Standing = {
  state: CallState;
  row: StepRow;
  /** How many of its calls had started, and how many of them had failed. */
  started: number;
  failed: number;
};

const isFailed = (row: StepRow) => statusOf(row.status, row.placeholder).attention;

function standingOf(
  calls: number[],
  rows: StepRow[],
  timeline: Timeline,
  at: number | null,
): Standing {
  let started = 0;
  let failed = 0;
  let shown = calls[0] as number;
  let failedCall: number | null = null;
  for (const call of calls) {
    const state = callState(timeline, rows, call, at);
    if (state === "waiting") {
      continue;
    }
    started += 1;
    shown = call;
    if (state === "done" && isFailed(rows[call] as StepRow)) {
      failed += 1;
      failedCall ??= call;
    }
  }
  // Read as a whole, a failed call speaks for its place: that is what needs a look.
  if (at === null && failedCall !== null) {
    shown = failedCall;
  }
  return {
    state: started === 0 ? "waiting" : callState(timeline, rows, shown, at),
    row: rows[shown] as StepRow,
    started,
    failed,
  };
}

/** A node's standing in words: nothing here is said by a colour alone. */
function wordsOf({ state, row, started, failed }: Standing, calls: number): string {
  if (row.placeholder) {
    return "not received";
  }
  if (state === "waiting") {
    return "waiting";
  }
  if (state === "running") {
    return calls > 1 ? `running, call ${started} of ${calls}` : "running";
  }
  if (failed > 0) {
    return calls > 1 ? `${failed} of ${calls} failed` : statusOf(row.status).word;
  }
  const time = formatDuration(row.latencyMs);
  return calls > 1 ? `call ${started} of ${calls}, ${time}` : time;
}

/** What a step says: what came out of it, what went wrong, or what it is working on. */
function saidBy(state: CallState, gist: StepGist | undefined): string | null {
  if (state === "waiting" || gist === undefined) {
    return null;
  }
  return state === "running" ? gist.input : (gist.error ?? gist.output);
}

const RING = {
  selected: "ring-2 ring-mark",
  now: "ring-2 ring-mark",
  plain: "ring-1 ring-line",
};

function VerdictWord({ verdict }: { verdict: Verdict | undefined }) {
  return verdict ? (
    <span
      className={`flex-none rounded-sm px-1 text-label font-medium ${verdict.wanted ? "bg-wash text-mark" : "bg-soft text-accent"}`}
    >
      {verdict.wanted ? "wanted" : "not wanted"}
    </span>
  ) : null;
}

function StepLink({
  workspaceId,
  traceId,
  stepId,
  label,
  current,
  children,
}: Owner & { stepId: string; label: string; current: boolean; children: ReactNode }) {
  return (
    <Link
      to="/w/$workspaceId/traces/$traceId"
      params={{ workspaceId, traceId }}
      search={{ step: stepId }}
      replace
      aria-label={label}
      aria-current={current ? "true" : undefined}
      className="block min-w-0 truncate font-medium after:absolute after:inset-0 after:rounded-lg after:content-[''] focus-visible:outline-none focus-visible:after:outline-2 focus-visible:after:outline-mark"
    >
      {children}
    </Link>
  );
}

type NodeCardProps = Owner & {
  placed: PlacedNode;
  state: CallState;
  words: string;
  failed: boolean;
  stepId: string;
  said: string | null;
  verdict: Verdict | undefined;
  selected: boolean;
  /** The moment on show is one of its calls. */
  now: boolean;
  broke: boolean;
  onToggle: (key: string, open: boolean) => void;
};

/** Memoized: while a trace plays, only the cards whose words change are drawn again. */
const NodeCard = memo(function NodeCard({
  placed,
  state,
  words,
  failed,
  stepId,
  said,
  verdict,
  selected,
  now,
  broke,
  onToggle,
  workspaceId,
  traceId,
}: NodeCardProps) {
  const { node, open, depth } = placed;
  const name = node.placeholder ? "not received" : (node.name ?? "unnamed");
  const type = node.runType ?? "run";
  const count = node.calls.length > 1 ? ` ×${node.calls.length}` : "";
  const inside = node.inside?.nodes.length ?? 0;
  const running = state === "running";
  const tone = failed ? "text-accent" : running || now ? "text-mark" : "text-muted";
  const ground = open
    ? depth % 2 === 0
      ? "bg-side"
      : "bg-bg"
    : failed
      ? "bg-soft"
      : state === "waiting"
        ? "bg-bg"
        : running || now
          ? "bg-wash"
          : "bg-panel";
  const standing = (
    <span className={`flex-none ${failed || running || now ? "font-medium" : ""} ${tone}`}>
      {broke ? `broke here, ${words}` : words}
    </span>
  );
  const link = (
    <StepLink
      workspaceId={workspaceId}
      traceId={traceId}
      stepId={stepId}
      label={`${name}, ${type}, ${broke ? "broke here, " : ""}${words}`}
      current={selected}
    >
      {name}
    </StepLink>
  );
  return (
    <div
      data-node={node.key}
      data-state={state}
      title={open ? undefined : name}
      style={{ left: placed.x, top: placed.y, width: placed.width, height: placed.height }}
      className={`absolute rounded-lg ${ground} ${now ? RING.now : selected ? RING.selected : RING.plain}`}
    >
      {open ? (
        <div style={{ height: HEAD_HEIGHT }} className="flex min-w-0 items-center gap-2 pr-1 pl-3">
          <span className="flex-none text-label text-muted">
            {type}
            {count}
          </span>
          {link}
          <VerdictWord verdict={verdict} />
          <span className="ml-auto text-label">{standing}</span>
          <Button
            aria-expanded
            aria-label={`Close ${name}`}
            className="relative z-1"
            onClick={() => onToggle(node.key, false)}
          >
            Close
          </Button>
        </div>
      ) : (
        <div className="flex h-full flex-col px-3 py-2">
          <div className="flex min-w-0 gap-2 text-label">
            <span className="min-w-0 truncate text-muted">
              {type}
              {count}
            </span>
            <span className="ml-auto flex-none">{standing}</span>
          </div>
          <div className="flex min-w-0 items-center gap-2">
            {link}
            <VerdictWord verdict={verdict} />
          </div>
          <p
            title={said ?? undefined}
            className={`text-label leading-[1.4] wrap-anywhere ${failed ? "text-accent" : "text-muted"} ${inside > 0 ? "line-clamp-1" : "line-clamp-2"}`}
          >
            {said}
          </p>
          {canOpen(node) ? (
            <button
              type="button"
              aria-expanded={false}
              aria-label={`Open ${name}, ${inside} inside`}
              onClick={() => onToggle(node.key, true)}
              className="absolute right-0 bottom-0 z-1 flex h-11 items-end rounded-md px-3 pb-1.5 text-label font-medium text-mark hover:underline"
            >
              Open {inside} inside
            </button>
          ) : inside > 0 ? (
            <span className="text-label text-muted">{inside} inside, too many to draw</span>
          ) : null}
        </div>
      )}
    </div>
  );
});

/** Where the request came in, or where the answer went out: both are the trace's one root. */
function EndCard({
  placed,
  root,
  state,
  said,
  verdict,
  selected,
  now,
  workspaceId,
  traceId,
}: Owner & {
  placed: PlacedEnd;
  root: StepRow;
  state: CallState;
  said: string | null;
  verdict: Verdict | undefined;
  selected: boolean;
  now: boolean;
}) {
  const isAnswer = placed.end === "answer";
  const failed = isAnswer && state === "done" && isFailed(root);
  const arrived = isAnswer ? state === "done" : state !== "waiting";
  const words = !arrived ? (isAnswer ? "not yet" : "waiting") : failed ? "error" : "";
  const title = isAnswer ? "Answer" : "Request";
  return (
    <div
      data-end={placed.end}
      style={{ left: placed.x, top: placed.y, width: placed.width, height: placed.height }}
      className={`absolute flex flex-col rounded-lg px-3 py-2 ${failed ? "bg-soft" : arrived ? "bg-wash" : "bg-bg"} ${now || selected ? RING.now : RING.plain}`}
    >
      <div className="flex min-w-0 items-center gap-2">
        <StepLink
          workspaceId={workspaceId}
          traceId={traceId}
          stepId={root.id}
          label={`${title} of ${root.name ?? "unnamed"}${words ? `, ${words}` : ""}`}
          current={selected}
        >
          <span className={failed ? "text-accent" : "text-mark"}>{title}</span>
        </StepLink>
        {isAnswer ? <VerdictWord verdict={verdict} /> : null}
        <span className={`ml-auto text-label ${failed ? "font-medium text-accent" : "text-muted"}`}>
          {words}
        </span>
      </div>
      <p
        title={said ?? undefined}
        className={`line-clamp-3 text-label leading-[1.4] wrap-anywhere ${failed ? "text-accent" : ""}`}
      >
        {arrived ? said : null}
      </p>
    </div>
  );
}

function Lines({
  edges,
  timeline,
  at,
  answered,
}: {
  edges: PlacedEdge[];
  timeline: Timeline;
  at: number | null;
  answered: boolean;
}) {
  const id = useId();
  const moment = at === null ? null : timeline.moments[at];
  return (
    <svg aria-hidden="true" className="pointer-events-none absolute inset-0 size-full">
      <defs>
        {(["bar", "mark", "line"] as const).map((tone) => (
          <marker
            key={tone}
            id={`${id}-${tone}`}
            viewBox="0 0 8 8"
            refX="4"
            refY="4"
            markerWidth="8"
            markerHeight="8"
            markerUnits="userSpaceOnUse"
            orient="auto"
          >
            <path
              d="M0 0.5L7 4L0 7.5Z"
              className={tone === "bar" ? "fill-bar" : tone === "mark" ? "fill-mark" : "fill-line"}
            />
          </marker>
        ))}
      </defs>
      {edges.map((edge) => {
        const taken =
          at === null ||
          (edge.to === "answer"
            ? answered
            : edge.steps.some((step) => (timeline.startAt[step] as number) <= at));
        const now =
          moment !== null &&
          moment !== undefined &&
          (edge.to === "answer"
            ? answered && at === timeline.moments.length - 1
            : moment.kind === "start" && edge.steps.includes(moment.row));
        const tone = now ? "mark" : taken ? "bar" : "line";
        return (
          <path
            key={edge.key}
            d={edge.path}
            fill="none"
            markerEnd={`url(#${id}-${tone})`}
            className={
              now
                ? "flow-now stroke-mark stroke-2"
                : taken
                  ? "stroke-bar stroke-[1.5]"
                  : "stroke-line stroke-[1.5]"
            }
          />
        );
      })}
    </svg>
  );
}

/** The size of the box the picture scrolls in, kept up to date. */
function useSize(element: { current: HTMLElement | null }) {
  const [size, setSize] = useState({ width: 0, height: 0 });
  useLayoutEffect(() => {
    const target = element.current;
    if (!target) {
      return undefined;
    }
    const read = () =>
      setSize((known) =>
        known.width === target.clientWidth && known.height === target.clientHeight
          ? known
          : { width: target.clientWidth, height: target.clientHeight },
      );
    read();
    if (typeof ResizeObserver === "undefined") {
      return undefined;
    }
    const observer = new ResizeObserver(read);
    observer.observe(target);
    return () => observer.disconnect();
  }, [element]);
  return size;
}

const calm = () => window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;

/** Brings a box of the picture into view, in the middle when it was out of it. */
function showBox(scroller: HTMLElement, box: Box, scale: number) {
  const place = (start: number, length: number, from: number, view: number): number => {
    const low = start * scale + PADDING;
    const high = low + length * scale;
    if (low >= from + 8 && high <= from + view - 8) {
      return from;
    }
    return Math.max(0, length * scale > view ? low - PADDING : (low + high - view) / 2);
  };
  const left = place(box.x, box.width, scroller.scrollLeft, scroller.clientWidth);
  const top = place(box.y, box.height, scroller.scrollTop, scroller.clientHeight);
  if (left !== scroller.scrollLeft || top !== scroller.scrollTop) {
    scroller.scrollTo?.({ left, top, behavior: calm() ? "auto" : "smooth" });
  }
}

const holds = (rows: StepRow[], calls: number[], index: number, whole: boolean): boolean =>
  calls.some(
    (call) =>
      call === index || (whole && call < index && index < (rows[call] as StepRow).subtreeEnd),
  );

/**
 * The trace as the architecture it went through: from the request, through every place
 * that worked on it, to the answer. docs/ui.md section 7.4.
 */
export function FlowView({
  trace,
  graph,
  playback,
  gists,
  gistsFailed,
  verdicts,
  selectedId,
  workspaceId,
  traceId,
}: Owner & {
  trace: TraceModel;
  graph: FlowGraph;
  playback: Playback;
  gists: Gists;
  gistsFailed: boolean;
  verdicts: Verdicts;
  selectedId: string | null;
}) {
  const { rows } = trace;
  const { timeline, at, moment, playing } = playback;
  const [turned, setTurned] = useState<ReadonlyMap<string, boolean>>(new Map());
  const first = useMemo(() => openedAtFirst(graph), [graph]);
  const layout = useMemo(
    () => layoutFlow(graph, (node: FlowNode) => turned.get(node.key) ?? first.has(node.key)),
    [graph, first, turned],
  );
  const toggle = useCallback(
    (key: string, open: boolean) => setTurned((known) => new Map(known).set(key, open)),
    [],
  );

  const scroller = useRef<HTMLDivElement>(null);
  const size = useSize(scroller);
  const [whole, setWhole] = useState(false);
  const fit = Math.min(
    1,
    (size.width - PADDING * 2) / layout.width,
    (size.height - PADDING * 2) / layout.height,
  );
  const scale = size.width === 0 ? 1 : Math.max(whole ? SMALLEST : READABLE, fit);

  const selectedIndex = useMemo(
    () => (selectedId === null ? -1 : rows.findIndex((row) => row.id === selectedId)),
    [rows, selectedId],
  );
  // What the picture is about right now: the moment that plays, else the step being read.
  const subject = moment?.row ?? selectedIndex;
  const subjectBox = useMemo((): Box | undefined => {
    // A trace opens on its root, and its flow at its start.
    if (subject < 0 || (moment === null && subject === graph.root)) {
      return undefined;
    }
    if (subject === graph.root) {
      const end = moment?.kind === "start" ? "request" : "answer";
      return layout.ends.find((placed) => placed.end === end);
    }
    return layout.nodes.findLast(({ node, open }) => holds(rows, node.calls, subject, !open));
  }, [subject, moment, layout, graph.root, rows]);
  const measured = size.width > 0;
  useEffect(() => {
    if (scroller.current && subjectBox && measured) {
      showBox(scroller.current, subjectBox, scale);
    }
  }, [subjectBox, scale, measured]);

  const root = graph.root === null ? null : (rows[graph.root] as StepRow);
  const rootState = root === null ? "done" : callState(timeline, rows, graph.root as number, at);
  const originIndex = rows.findIndex((row) => row.id === trace.originId);
  const steps = trace.runCount.toLocaleString("en-US");

  return (
    <section
      aria-label="Flow"
      style={{ flexBasis: layout.height * scale + PADDING * 2 + TOP }}
      className="flex max-h-[60dvh] min-h-52 min-w-0 shrink-0 grow-0 flex-col"
    >
      <div className="flex h-11 flex-none items-center gap-2 pr-2 pl-5">
        <h2 className="text-label font-medium text-muted">Flow</h2>
        <span className="min-w-0 truncate text-label text-muted">
          {trace.runCount === 1 ? "1 step" : `${steps} steps`}
          {gistsFailed ? ". What each one said could not be read." : ""}
        </span>
        {fit < READABLE ? (
          <Button className="ml-auto" aria-pressed={whole} onClick={() => setWhole(!whole)}>
            {whole ? "Readable size" : "Fit in view"}
          </Button>
        ) : null}
      </div>
      <div
        ref={scroller}
        role="group"
        aria-label="Flow, scrollable"
        // Tabbable: the keyboard scrolls the picture through this.
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex
        tabIndex={0}
        className="min-h-0 flex-1 overflow-auto"
      >
        <div
          className="relative mx-auto my-auto"
          style={{
            width: layout.width * scale + PADDING * 2,
            height: layout.height * scale + PADDING * 2,
          }}
        >
          <div
            className="absolute origin-top-left"
            style={{
              left: PADDING,
              top: PADDING,
              width: layout.width,
              height: layout.height,
              transform: scale === 1 ? undefined : `scale(${scale})`,
            }}
          >
            {/* Open nodes lie under the lines that cross them, and their cards over both. */}
            {layout.ends.slice(0, 1).map((placed) => (
              <EndCard
                key={placed.end}
                placed={placed}
                root={root as StepRow}
                state={rootState}
                said={gists?.get(root?.id ?? "")?.input ?? null}
                verdict={undefined}
                selected={false}
                now={!playing && moment?.kind === "start" && moment.row === graph.root}
                workspaceId={workspaceId}
                traceId={traceId}
              />
            ))}
            {layout.nodes.map((placed) => {
              const { node, open } = placed;
              const standing = standingOf(node.calls, rows, timeline, at);
              return (
                <NodeCard
                  key={node.key}
                  placed={placed}
                  state={standing.state}
                  words={wordsOf(standing, node.calls.length)}
                  failed={standing.failed > 0}
                  stepId={standing.row.id}
                  said={saidBy(standing.state, gists?.get(standing.row.id))}
                  verdict={at === null ? verdicts.get(standing.row.id) : undefined}
                  selected={at === null && holds(rows, node.calls, selectedIndex, !open)}
                  now={moment !== null && holds(rows, node.calls, moment.row, !open)}
                  broke={
                    standing.failed > 0 &&
                    originIndex >= 0 &&
                    holds(rows, node.calls, originIndex, !open)
                  }
                  onToggle={toggle}
                  workspaceId={workspaceId}
                  traceId={traceId}
                />
              );
            })}
            {layout.ends.slice(1).map((placed) => (
              <EndCard
                key={placed.end}
                placed={placed}
                root={root as StepRow}
                state={rootState}
                said={saidBy("done", gists?.get(root?.id ?? ""))}
                verdict={at === null ? verdicts.get(root?.id ?? "") : undefined}
                selected={at === null && selectedIndex === graph.root}
                now={moment?.kind === "end" && moment.row === graph.root}
                workspaceId={workspaceId}
                traceId={traceId}
              />
            ))}
            <Lines
              edges={layout.edges}
              timeline={timeline}
              at={at}
              answered={rootState === "done"}
            />
          </div>
        </div>
      </div>
    </section>
  );
}
