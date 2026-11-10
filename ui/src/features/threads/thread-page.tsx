import { Link, useParams } from "@tanstack/react-router";
import { type ReactNode, useEffect, useRef } from "react";

import type { components } from "../../api/schema.gen.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { MISSING, formatCost, formatDuration, formatTokens } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { StatusText } from "../../design/status-text.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { rootStateWord } from "../traces/trace-row.ts";
import { ThreadActions, ThreadFeedback } from "./thread-feedback.tsx";
import { useThread } from "./use-thread.ts";

type ThreadSummary = components["schemas"]["ThreadSummary"];
type RunSummary = components["schemas"]["RunSummary"];
type TraceSummary = components["schemas"]["TraceSummary"];

const ROUTE = "/w/$workspaceId/p/$projectId/threads/$threadId";

/** Where the contract cuts a preview: Unicode scalar values, not UTF-16 units. */
const PREVIEW_LIMIT = 2048;

const turnsWord = (count: number) =>
  `${count.toLocaleString("en-US")} ${count === 1 ? "turn" : "turns"}`;

/** Failed root turns, and rootless turns holding a failed run: named apart, never added. */
function failedWord(thread: ThreadSummary | undefined): string {
  const failed = thread?.error_count ?? 0;
  const rootless = thread?.rootless_error_turn_count ?? 0;
  const words = [
    failed > 0 ? `${turnsWord(failed)} failed` : null,
    rootless > 0 ? `${rootless.toLocaleString("en-US")} rootless with a failed run` : null,
  ];
  return words.filter((word) => word !== null).join(", ");
}

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="flex flex-col">
      <dt className="text-label text-muted">{label}</dt>
      <dd>{children}</dd>
    </div>
  );
}

function ThreadFacts({ thread, readAt }: { thread: ThreadSummary; readAt: number }) {
  return (
    <dl className="flex flex-wrap gap-x-8 gap-y-2 px-5 pt-3">
      <Fact label="Turns">
        <MonoValue>
          {thread.turn_count.toLocaleString("en-US")}
          {thread.rootless_turn_count > 0
            ? `, ${thread.rootless_turn_count.toLocaleString("en-US")} rootless`
            : ""}
        </MonoValue>
      </Fact>
      <Fact label="Errors">
        <MonoValue>
          {thread.error_count.toLocaleString("en-US")}
          {thread.rootless_error_turn_count > 0
            ? `, ${thread.rootless_error_turn_count.toLocaleString("en-US")} rootless`
            : ""}
        </MonoValue>
      </Fact>
      <Fact label="First turn">
        <TimeAgo value={thread.first_start_time} now={readAt} />
      </Fact>
      <Fact label="Last active">
        <TimeAgo value={thread.last_start_time} now={readAt} />
      </Fact>
      {/* `last_end_time` never means the thread is complete, so this is all it says. */}
      <Fact label="Last known end">
        <TimeAgo value={thread.last_end_time} now={readAt} />
      </Fact>
      <Fact label="Tokens">
        <MonoValue>{formatTokens(thread.total_tokens)}</MonoValue>
      </Fact>
      <Fact label="Cost">
        <MonoValue>{formatCost(thread.total_cost)}</MonoValue>
      </Fact>
    </dl>
  );
}

function Preview({ label, text, absent }: { label: string; text: string | null; absent: string }) {
  return (
    <div className="flex flex-col gap-1">
      <h3 className="text-label font-medium text-muted">{label}</h3>
      {text === null ? (
        <span className="text-muted">{absent}</span>
      ) : (
        <>
          <p className="font-mono text-label leading-[1.55] wrap-anywhere whitespace-pre-wrap">
            {text}
          </p>
          {Array.from(text).length >= PREVIEW_LIMIT ? (
            <span className="text-label text-muted">
              Cut at {PREVIEW_LIMIT.toLocaleString("en-US")} characters. The trace has the rest.
            </span>
          ) : null}
        </>
      )}
    </div>
  );
}

function Figure({ label, children }: { label: string; children: ReactNode }) {
  return (
    <span>
      <span className="text-label text-muted">{label}</span> <MonoValue>{children}</MonoValue>
    </span>
  );
}

function Turn({
  turn,
  rootless,
  position,
  workspaceId,
  readAt,
}: {
  turn: RunSummary;
  /** The trace of a turn that has no root: docs/ui.md section 8. */
  rootless: TraceSummary | undefined;
  position: number;
  workspaceId: string;
  readAt: number;
}) {
  const running = turn.status === "pending";
  // A rootless turn is its head run, whose status, end and previews are a child's and not
  // the turn's: unknown, never read as ok or as the turn's answer.
  if (turn.is_root === false) {
    const word = rootStateWord(rootless?.root_state);
    return (
      <li className="flex flex-col gap-2">
        <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
          <h2 className="font-medium">Turn {position.toLocaleString("en-US")}</h2>
          <span className="min-w-0 wrap-anywhere">
            {turn.name ?? <span className="text-muted">unnamed</span>}
          </span>
          <StatusText status={rootless?.status ?? null} />
          {word === null ? null : <span className="text-muted">{word}</span>}
          {rootless && rootless.error_run_count > 0 ? (
            <span className="font-medium text-accent">
              {rootless.error_run_count.toLocaleString("en-US")} failed
            </span>
          ) : null}
          <span className="text-muted">
            <TimeAgo value={turn.start_time} now={readAt} />
          </span>
          <Figure label="Duration">unknown</Figure>
          <Figure label="Tokens">{formatTokens(rootless?.total_tokens)}</Figure>
          <Figure label="Cost">{formatCost(rootless?.total_cost)}</Figure>
          <Link
            to="/w/$workspaceId/traces/$traceId"
            params={{ workspaceId, traceId: turn.trace_id }}
            search={{}}
            aria-label={`Open trace of turn ${position}`}
            className={`${STANDALONE_LINK} ml-auto`}
          >
            Open trace
          </Link>
        </div>
        <Preview label="Input" text={rootless?.inputs_preview ?? null} absent="unknown" />
        <Preview label="Output" text={rootless?.outputs_preview ?? null} absent="unknown" />
      </li>
    );
  }
  return (
    <li className="flex flex-col gap-2">
      <div className="flex flex-wrap items-baseline gap-x-3 gap-y-1">
        <h2 className="font-medium">Turn {position.toLocaleString("en-US")}</h2>
        <span className="min-w-0 wrap-anywhere">
          {turn.name ?? <span className="text-muted">unnamed</span>}
        </span>
        <StatusText status={turn.status} />
        <span className="text-muted">
          <TimeAgo value={turn.start_time} now={readAt} />
        </span>
        <Figure label="Duration">{running ? MISSING : formatDuration(turn.latency_ms)}</Figure>
        <Figure label="Tokens">{formatTokens(turn.total_tokens)}</Figure>
        <Figure label="Cost">{formatCost(turn.total_cost)}</Figure>
        <Link
          to="/w/$workspaceId/traces/$traceId"
          params={{ workspaceId, traceId: turn.trace_id }}
          search={{}}
          aria-label={`Open trace of turn ${position}`}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          Open trace
        </Link>
      </div>
      <Preview label="Input" text={turn.inputs_preview ?? null} absent="No input" />
      <Preview
        label="Output"
        text={turn.outputs_preview ?? null}
        absent={running ? "No output yet" : "No output"}
      />
      {turn.error_preview ? (
        <div className="rounded-md bg-soft px-3 py-2.5 font-mono text-label wrap-anywhere whitespace-pre-wrap text-accent">
          {turn.error_preview}
        </div>
      ) : null}
    </li>
  );
}

function BackLink({ workspaceId, projectId }: { workspaceId: string; projectId: string }) {
  return (
    <>
      <Link
        to="/w/$workspaceId/p/$projectId/threads"
        params={{ workspaceId, projectId }}
        className="flex min-h-11 min-w-11 items-center rounded-md px-2.5 font-medium text-muted hover:bg-hover hover:text-ink"
      >
        All threads
      </Link>
      <span aria-hidden="true" className="text-muted">
        /
      </span>
    </>
  );
}

export function ThreadPage() {
  const { workspaceId, projectId, threadId } = useParams({ from: ROUTE });
  const detail = useThread(workspaceId, projectId, threadId);
  const list = useRef<HTMLOListElement>(null);
  const loadMore = useRef<HTMLButtonElement>(null);
  /** The first turn of a page the user asked for, once Load more has gone away. */
  const handBackTo = useRef<number | null>(null);

  const pages = detail.data?.pages;
  const summary = pages?.at(-1)?.thread;
  const readAt = pages?.at(-1)?.readAt ?? 0;
  const turns = pages?.flatMap((page) => page.turns) ?? [];
  const rootlessTraces = new Map(
    (pages?.flatMap((page) => page.rootless_traces) ?? []).map((trace) => [trace.trace_id, trace]),
  );
  const { hasNextPage, isFetchingNextPage, isFetchNextPageError } = detail;

  // Load more goes away with the last page, and the keyboard's place must not go with it.
  // It went to the body only if it was still on the button; if it has moved on, it stays.
  useEffect(() => {
    if (handBackTo.current !== null && !hasNextPage && !isFetchingNextPage) {
      if (document.activeElement === document.body) {
        const links = list.current?.querySelectorAll<HTMLElement>("li a");
        links?.item(handBackTo.current)?.focus();
      }
      handBackTo.current = null;
    }
  }, [hasNextPage, isFetchingNextPage]);

  /** Where the keyboard goes when a retried next page goes away with its note. */
  const afterNextPage = () =>
    loadMore.current ??
    list.current?.querySelectorAll<HTMLElement>("li a").item(handBackTo.current ?? 0) ??
    null;

  return (
    <>
      <PageHeader
        before={<BackLink workspaceId={workspaceId} projectId={projectId} />}
        title={threadId}
        attention={failedWord(summary)}
      />
      {detail.isError && pages && !isFetchNextPageError ? (
        <div className="pt-2">
          <StaleNote error={detail.error} onRetry={() => void detail.refetch()} />
        </div>
      ) : null}
      {summary ? <ThreadFacts thread={summary} readAt={readAt} /> : null}
      {/* Always there, section 2.6: Load more adds turns above a button that keeps the focus. */}
      <output className="block px-5 pt-3 text-muted empty:p-0">
        {turns.length > 0 ? (
          <>
            <MonoValue>{turns.length.toLocaleString("en-US")}</MonoValue>{" "}
            {turns.length === 1 ? "turn" : "turns"} loaded
            {hasNextPage ? ", more to load" : ""}
          </>
        ) : null}
      </output>
      {detail.isPending ? (
        <StateView kind="loading" />
      ) : !pages ? (
        <StateView kind="error" error={detail.error} onRetry={() => void detail.refetch()} />
      ) : (
        <>
          {turns.length === 0 ? (
            <StateView kind="empty" title="This thread has no turns to show" />
          ) : (
            <ol ref={list} aria-label="Turns" className="flex flex-col gap-5 px-5 py-4">
              {turns.map((turn, index) => (
                <Turn
                  key={turn.id}
                  turn={turn}
                  rootless={rootlessTraces.get(turn.trace_id)}
                  position={index + 1}
                  workspaceId={workspaceId}
                  readAt={readAt}
                />
              ))}
            </ol>
          )}
          {hasNextPage ? (
            <div className="flex flex-col items-start gap-2 px-5 pb-4">
              <Button
                ref={loadMore}
                className="-ml-2.5"
                waiting={isFetchingNextPage}
                onClick={() => {
                  handBackTo.current = turns.length;
                  void detail.fetchNextPage();
                }}
              >
                {isFetchingNextPage ? "Loading ..." : "Load more turns"}
              </Button>
              {/* In place, section 6: the reader is here, at the end of the turns. */}
              {isFetchNextPageError ? (
                <div className="-mx-5">
                  <StaleNote
                    error={detail.error}
                    onRetry={() => void detail.fetchNextPage()}
                    focusAfter={afterNextPage}
                  />
                </div>
              ) : null}
            </div>
          ) : null}
          <ThreadFeedback
            workspaceId={workspaceId}
            projectId={projectId}
            threadId={threadId}
            stats={summary?.feedback_stats}
          />
          <ThreadActions workspaceId={workspaceId} projectId={projectId} threadId={threadId} />
        </>
      )}
    </>
  );
}
