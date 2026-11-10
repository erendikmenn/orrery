import { Link } from "@tanstack/react-router";
import { type ReactNode, useEffect, useRef, useState } from "react";

import { type ExactJson, exactMember, memberOf, sourceOf } from "../../api/json-text.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { formatCost, formatDuration, formatTokens } from "../../design/format.ts";
import { JsonBlock } from "../../design/json-block.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { StatusText } from "../../design/status-text.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { Fact } from "../datasets/fact.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { useRetryFocus } from "../rules/retry-focus.ts";
import {
  type PayloadField,
  type QueueItem,
  type RunDetail,
  useFullPayload,
  useTargetRun,
  useTargetThread,
} from "./queries.ts";
import { formatBytes } from "./view.ts";

type PayloadSource =
  | { kind: "none" }
  | { kind: "inline"; text: string }
  | { kind: "offloaded"; preview: string | null; sizeBytes: number | null };

function sourceOfField(exact: ExactJson<RunDetail>, field: PayloadField): PayloadSource {
  const node = memberOf(exact.root, field);
  if (node === undefined || node.kind !== "object") {
    return { kind: "none" };
  }
  if (memberOf(node, "offloaded")?.kind === "true") {
    const preview = memberOf(node, "preview");
    const size = memberOf(node, "size_bytes");
    return {
      kind: "offloaded",
      preview:
        preview?.kind === "string" ? (JSON.parse(sourceOf(exact.text, preview)) as string) : null,
      sizeBytes: size?.kind === "number" ? Number(sourceOf(exact.text, size)) : null,
    };
  }
  const value = exactMember(exact, "value", node);
  return value === null ? { kind: "none" } : { kind: "inline", text: value };
}

/** A preview stops at 8 KiB, so it is plain text and not JSON in general. */
function PlainPreview({ title, text }: { title: string; text: string }) {
  return (
    <section aria-label={`${title}, start of the value`} className="flex min-w-0 flex-col gap-1">
      <h3 className="text-label font-medium text-muted">{title}, start of the value</h3>
      <pre className="rounded-md bg-panel p-3 font-mono text-label leading-[1.55] wrap-anywhere whitespace-pre-wrap text-ink">
        {text}
      </pre>
    </section>
  );
}

function Payload({
  title,
  field,
  source,
  absent = "Not recorded.",
  preview,
  whole,
  workspaceId,
  runId,
  traceId,
}: {
  title: string;
  field: PayloadField;
  source: PayloadSource;
  /** What a value that is not there reads as: an open run's output is simply not there yet. */
  absent?: string;
  /** How to show an offloaded value's start and the full value, when not as JSON. */
  preview?: (text: string) => ReactNode;
  whole?: (text: string) => ReactNode;
  workspaceId: string;
  runId: string;
  traceId: string | undefined;
}) {
  const [asked, setAsked] = useState(false);
  const full = useFullPayload(workspaceId, runId, traceId, field, asked);
  // Load goes away once pressed: the keyboard waits on this block, section 2.6.
  const block = useRef<HTMLDivElement>(null);
  const retrying = useRetryFocus(!full.isFetching, () => block.current);
  if (source.kind === "none") {
    return (
      <section aria-label={title} className="flex flex-col gap-1">
        <h3 className="text-label font-medium text-muted">{title}</h3>
        <p className="text-muted">{absent}</p>
      </section>
    );
  }
  const showWhole = whole ?? ((text: string) => <JsonBlock label={title} text={text} level={3} />);
  if (source.kind === "inline") {
    return showWhole(source.text);
  }
  if (full.data !== undefined) {
    return showWhole(full.data);
  }
  return (
    <div ref={block} tabIndex={-1} className="flex min-w-0 flex-col gap-2">
      {source.preview ? (
        preview ? (
          preview(source.preview)
        ) : (
          <PlainPreview title={title} text={source.preview} />
        )
      ) : null}
      {full.isError ? (
        <StateView kind="error" error={full.error} onRetry={retrying(() => full.refetch())} />
      ) : (
        <div>
          <Button
            strong
            className="-ml-2.5"
            aria-disabled={asked}
            onClick={() => {
              block.current?.focus();
              setAsked(true);
            }}
          >
            {asked
              ? "Loading ..."
              : `Load the full ${title.toLowerCase()}${source.sizeBytes === null ? "" : `, ${formatBytes(source.sizeBytes)}`}`}
          </Button>
        </div>
      )}
    </div>
  );
}

/** A stored error is usually a JSON string; what the API stored otherwise is shown as it is. */
function errorText(stored: string): string {
  try {
    const parsed: unknown = JSON.parse(stored);
    return typeof parsed === "string" ? parsed : stored;
  } catch {
    return stored;
  }
}

function ErrorText({ text }: { text: string }) {
  return (
    <div className="rounded-md bg-soft px-3 py-2.5 font-mono text-label wrap-anywhere whitespace-pre-wrap text-accent">
      {text}
    </div>
  );
}

const showErrorStart = (text: string) => <ErrorText text={text} />;
const showWholeError = (text: string) => <ErrorText text={errorText(text)} />;

/** A run's error. An offloaded one shows its 8 KiB start, and loads whole on request. */
function ErrorBlock({
  source,
  workspaceId,
  runId,
  traceId,
}: {
  source: PayloadSource;
  workspaceId: string;
  runId: string;
  traceId: string | undefined;
}) {
  if (source.kind === "none") {
    return null;
  }
  return (
    <Payload
      title="Error"
      field="error"
      source={source}
      preview={showErrorStart}
      whole={showWholeError}
      workspaceId={workspaceId}
      runId={runId}
      traceId={traceId}
    />
  );
}

type TargetProps = {
  workspaceId: string;
  item: QueueItem;
  /** Says whether the target failed to load, so the form can refuse to score it blind. */
  onUnreadable: (unreadable: boolean) => void;
};

function RunTarget({ workspaceId, item, onUnreadable }: TargetProps) {
  const runId = item.run_id as string;
  const traceId = item.trace_id ?? undefined;
  const run = useTargetRun(workspaceId, runId, traceId);
  const exact = run.data;
  const box = useRef<HTMLDivElement>(null);
  const retrying = useRetryFocus(!run.isFetching, () => box.current);
  const unreadable = exact === undefined && run.isError;
  useEffect(() => onUnreadable(unreadable), [onUnreadable, unreadable]);

  if (exact === undefined) {
    return (
      <div ref={box} tabIndex={-1}>
        {run.isError ? (
          <StateView kind="error" error={run.error} onRetry={retrying(() => run.refetch())} />
        ) : (
          <StateView kind="loading" label="Loading the run ..." />
        )}
      </div>
    );
  }
  const value = exact.value;
  const now = run.dataUpdatedAt;
  const payload = (field: PayloadField) => sourceOfField(exact, field);
  const open = value.status === "pending";
  return (
    <div ref={box} tabIndex={-1} className="flex min-w-0 flex-col gap-4">
      <LiveNote>
        {run.isError ? (
          <StaleNote error={run.error} onRetry={retrying(() => run.refetch())} />
        ) : null}
      </LiveNote>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h2 className="text-heading font-semibold wrap-anywhere">{value.name}</h2>
        <MonoValue className="text-muted">{value.run_type}</MonoValue>
        <StatusText status={value.status} />
        {value.trace_id ? (
          <Link
            to="/w/$workspaceId/traces/$traceId"
            params={{ workspaceId, traceId: value.trace_id }}
            search={{ step: runId }}
            className={`${STANDALONE_LINK} ml-auto`}
          >
            Open in the trace
          </Link>
        ) : null}
      </div>
      <dl className="flex flex-wrap gap-x-6 gap-y-3">
        <Fact label="Duration">
          <MonoValue>{open ? "-" : formatDuration(value.latency_ms)}</MonoValue>
        </Fact>
        <Fact label="Tokens">
          <MonoValue>{formatTokens(value.total_tokens)}</MonoValue>
        </Fact>
        <Fact label="Cost">
          <MonoValue>{formatCost(value.total_cost)}</MonoValue>
        </Fact>
        <Fact label="Started">
          <TimeAgo value={value.start_time} now={now} />
        </Fact>
        {open ? (
          <Fact label="Last event">
            <TimeAgo value={value.last_received_at} now={now} />
          </Fact>
        ) : null}
      </dl>
      <ErrorBlock
        source={payload("error")}
        workspaceId={workspaceId}
        runId={runId}
        traceId={traceId}
      />
      <Payload
        title="Input"
        field="inputs"
        source={payload("inputs")}
        workspaceId={workspaceId}
        runId={runId}
        traceId={traceId}
      />
      <Payload
        title="Output"
        field="outputs"
        source={payload("outputs")}
        absent={open ? "No output yet" : undefined}
        workspaceId={workspaceId}
        runId={runId}
        traceId={traceId}
      />
    </div>
  );
}

function ThreadTarget({ workspaceId, item, onUnreadable }: TargetProps) {
  const threadId = item.thread_id as string;
  const { thread, turns, summary } = useTargetThread(workspaceId, item.project_id, threadId);
  const box = useRef<HTMLDivElement>(null);
  const pressedMore = useRef(false);
  const retrying = useRetryFocus(!thread.isFetching, () => box.current);
  const last = !thread.hasNextPage;
  const unreadable = summary === undefined && thread.isError;
  useEffect(() => onUnreadable(unreadable), [onUnreadable, unreadable]);

  // Load more goes away with the last page: section 2.6 of docs/ui.md.
  useEffect(() => {
    if (pressedMore.current && last) {
      pressedMore.current = false;
      box.current?.focus();
    }
  }, [last]);

  if (summary === undefined) {
    return (
      <div ref={box} tabIndex={-1}>
        {thread.isError ? (
          <StateView kind="error" error={thread.error} onRetry={retrying(() => thread.refetch())} />
        ) : (
          <StateView kind="loading" label="Loading the thread ..." />
        )}
      </div>
    );
  }
  const now = thread.dataUpdatedAt;
  return (
    <div ref={box} tabIndex={-1} className="flex min-w-0 flex-col gap-4">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h2 className="min-w-0 text-heading font-semibold wrap-anywhere">{threadId}</h2>
        <Link
          to="/w/$workspaceId/p/$projectId/threads/$threadId"
          params={{ workspaceId, projectId: item.project_id, threadId }}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          Open the thread
        </Link>
      </div>
      <dl className="flex flex-wrap gap-x-6 gap-y-3">
        <Fact label="Turns">
          <MonoValue>{summary.turn_count.toLocaleString("en-US")}</MonoValue>
        </Fact>
        <Fact label="Tokens">
          <MonoValue>{formatTokens(summary.total_tokens)}</MonoValue>
        </Fact>
        <Fact label="Cost">
          <MonoValue>{formatCost(summary.total_cost)}</MonoValue>
        </Fact>
        <Fact label="Last turn">
          <TimeAgo value={summary.last_start_time} now={now} />
        </Fact>
      </dl>
      <ol className="flex min-w-0 flex-col gap-3">
        {turns.map((turn) => (
          <li key={turn.id} className="flex min-w-0 flex-col gap-1 rounded-md bg-panel p-3">
            <div className="flex flex-wrap items-center gap-x-3">
              <span className="wrap-anywhere">{turn.name}</span>
              <StatusText status={turn.status} />
              <span className="text-muted">
                <TimeAgo value={turn.start_time} now={now} />
              </span>
            </div>
            {turn.inputs_preview ? (
              <p className="font-mono text-label wrap-anywhere whitespace-pre-wrap">
                {turn.inputs_preview}
              </p>
            ) : null}
            {turn.outputs_preview ? (
              <p className="font-mono text-label wrap-anywhere whitespace-pre-wrap text-muted">
                {turn.outputs_preview}
              </p>
            ) : null}
          </li>
        ))}
      </ol>
      <LiveNote>
        {thread.isError ? (
          <StaleNote
            error={thread.error}
            onRetry={retrying(() =>
              thread.isFetchNextPageError ? thread.fetchNextPage() : thread.refetch(),
            )}
          />
        ) : null}
      </LiveNote>
      {thread.hasNextPage ? (
        <div>
          <Button
            className="-ml-2.5"
            aria-disabled={thread.isFetchingNextPage}
            onClick={() => {
              if (!thread.isFetchingNextPage) {
                pressedMore.current = true;
                void thread.fetchNextPage();
              }
            }}
          >
            {thread.isFetchingNextPage ? "Loading ..." : "Load more turns"}
          </Button>
        </div>
      ) : null}
    </div>
  );
}

export function ReviewTarget({ workspaceId, item, onUnreadable }: TargetProps) {
  return item.target_kind === "thread" && item.thread_id ? (
    <ThreadTarget workspaceId={workspaceId} item={item} onUnreadable={onUnreadable} />
  ) : item.run_id ? (
    <RunTarget workspaceId={workspaceId} item={item} onUnreadable={onUnreadable} />
  ) : (
    <StateView kind="empty" title="This item names no run or thread">
      <p>It can only be skipped.</p>
    </StateView>
  );
}
