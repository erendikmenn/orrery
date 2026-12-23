import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { useMemo, useState } from "react";

import { isNotFound } from "../../api/errors.ts";
import { Button } from "../../design/button.tsx";
import { formatCost, formatTokens } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue } from "../../design/values.tsx";
import { focusPage } from "../shell/route-focus.ts";
import { rootStateWord } from "../traces/trace-row.ts";
import { type FlowGraph, flowOf } from "./flow-model.ts";
import { FlowView } from "./flow-view.tsx";
import { PlaybackBar } from "./playback-bar.tsx";
import { StepDetail } from "./step-detail.tsx";
import { StepLinks } from "./step-links.tsx";
import { StepTree } from "./step-tree.tsx";
import type { StepRow } from "./trace-model.ts";
import { usePlayback } from "./use-playback.ts";
import type { LoadedTrace } from "./use-trace.ts";
import { useStepGists, useTrace, useTraceFeedback, useTraceProject } from "./use-trace.ts";
import { verdictsOf } from "./verdict.ts";

const ROUTE = "/w/$workspaceId/traces/$traceId";
const API_RUN_CAP = 50_000;

export function failedWord(model: { failedCount: number; capped: boolean }) {
  if (model.failedCount === 0) {
    return undefined;
  }
  const count = model.failedCount.toLocaleString("en-US");
  const noun = model.failedCount === 1 ? "step" : "steps";
  return `${model.capped ? "at least " : ""}${count} ${noun} failed`;
}

function BackLink({ trace, workspaceId }: { trace: LoadedTrace | undefined; workspaceId: string }) {
  const projectId = trace?.headProjectId;
  const project = useTraceProject(workspaceId, projectId);
  const name = isNotFound(project.error) ? null : project.data?.name;
  const label = "All traces";
  const className =
    "flex min-h-11 min-w-11 items-center rounded-md px-2.5 font-medium text-muted hover:bg-hover hover:text-ink";
  return (
    <>
      {projectId && !isNotFound(project.error) ? (
        <Link
          to="/w/$workspaceId/p/$projectId/traces"
          params={{ workspaceId, projectId }}
          className={className}
        >
          {label}
        </Link>
      ) : (
        <Link to="/w/$workspaceId" params={{ workspaceId }} className={className}>
          {label}
        </Link>
      )}
      {name ? <span className="min-w-0 text-muted wrap-anywhere">in {name}</span> : null}
      <span aria-hidden="true" className="text-muted">
        /
      </span>
    </>
  );
}

function Totals({ trace }: { trace: LoadedTrace }) {
  return (
    <span className="ml-auto flex flex-wrap gap-3 text-muted">
      <span>
        <MonoValue>{formatTokens(trace.totalTokens)}</MonoValue>{" "}
        {trace.totalTokens === 1 ? "token" : "tokens"}
      </span>
      <MonoValue>{formatCost(trace.totalCost)}</MonoValue>
    </span>
  );
}

function CappedNote({ trace }: { trace: LoadedTrace }) {
  if (!trace.capped) {
    return null;
  }
  return (
    <p className="px-5 pt-2 text-muted">
      First {API_RUN_CAP.toLocaleString("en-US")} of {trace.runCount.toLocaleString("en-US")} steps.
      The rest cannot be read as a tree, though a step can still be opened by its id.
    </p>
  );
}

/** docs/ui.md section 7.4. `absent` says only that no root arrived, so never in accent. */
function RootNote({ trace }: { trace: LoadedTrace }) {
  const word = rootStateWord(trace.rootState);
  if (word === null) {
    return null;
  }
  return (
    <p className="px-5 pt-2 text-muted">
      <span className="font-medium">{word}</span>: its status, latency, input and output are
      unknown.
      {trace.remoteParent ? " Its parent is in another process." : ""}
    </p>
  );
}

/** The row of a step, if it is in the tree. The tree can hold 50,000. */
function rowById(rows: StepRow[], id: string): StepRow | null {
  return rows.find((row) => row.id === id) ?? null;
}

/**
 * The step a trace opens on, decided once when its tree first answers. An open trace's
 * first failure can change at any poll, and that must not move a panel someone is using.
 */
function useOpeningStep(traceId: string, defaultStepId: string | null): string | null {
  const [opening, setOpening] = useState<{ traceId: string; stepId: string } | null>(null);
  const pinned = opening?.traceId === traceId;
  if (!pinned && defaultStepId !== null) {
    setOpening({ traceId, stepId: defaultStepId });
  }
  return pinned ? opening.stepId : defaultStepId;
}

/** What moves in a trace: its flow, the bar that plays it, and the tree with its waterfall. */
function Journey({
  trace,
  graph,
  selectedId,
  workspaceId,
  traceId,
}: {
  trace: LoadedTrace;
  graph: FlowGraph | null;
  selectedId: string | null;
  workspaceId: string;
  traceId: string;
}) {
  const navigate = useNavigate({ from: ROUTE });
  const gists = useStepGists(workspaceId, graph === null ? undefined : trace);
  const feedback = useTraceFeedback(workspaceId, traceId);
  const verdicts = useMemo(
    () => verdictsOf(feedback.data?.pages.flatMap((page) => page.items) ?? []),
    [feedback.data],
  );
  const playback = usePlayback(trace.rows, (index) => {
    const step = trace.rows[index]?.id;
    void navigate({ search: (current) => ({ ...current, step }), replace: true });
  });
  return (
    <>
      {graph === null ? (
        <p className="px-5 pt-2 text-muted">
          This trace has too many steps to draw as a flow. Its steps are all here.
        </p>
      ) : (
        <>
          <FlowView
            trace={trace}
            graph={graph}
            playback={playback}
            gists={gists.data}
            gistsFailed={gists.isError}
            verdicts={verdicts}
            selectedId={selectedId}
            workspaceId={workspaceId}
            traceId={traceId}
          />
          <PlaybackBar trace={trace} playback={playback} gists={gists.data} />
        </>
      )}
      <section
        aria-label="Steps"
        className="flex h-[55dvh] min-h-64 min-w-0 shrink-0 flex-col @min-[860px]:h-auto @min-[860px]:flex-1"
      >
        <StepTree
          trace={trace}
          workspaceId={workspaceId}
          traceId={traceId}
          selectedId={selectedId}
          initialStepId={selectedId}
          playheadMs={playback.moment?.atMs ?? null}
        />
      </section>
    </>
  );
}

export function TracePage() {
  const { workspaceId, traceId } = useParams({ from: ROUTE });
  const search = useSearch({ from: ROUTE });
  const tree = useTrace(workspaceId, traceId);

  const trace = tree.data;
  const openingStep = useOpeningStep(traceId, trace?.defaultStepId ?? null);
  const selectedId = search.step ?? openingStep;
  const selectedRow = trace && selectedId !== null ? rowById(trace.rows, selectedId) : null;
  const rows = trace?.rows;
  const graph = useMemo(() => (rows ? flowOf(rows) : null), [rows]);
  const title = trace ? (trace.headName ?? "unnamed") : "Trace";

  return (
    <>
      <PageHeader
        before={<BackLink trace={trace} workspaceId={workspaceId} />}
        title={title}
        attention={(trace ? failedWord(trace) : undefined) ?? ""}
      >
        {trace ? <Totals trace={trace} /> : null}
      </PageHeader>
      {tree.isError && trace ? (
        <div className="pt-2">
          <StaleNote error={tree.error} onRetry={() => void tree.refetch()} />
        </div>
      ) : null}
      {trace ? <CappedNote trace={trace} /> : null}
      {trace ? <RootNote trace={trace} /> : null}
      <div className="@container flex min-h-64 flex-1 flex-col">
        <div className="flex min-h-0 flex-1 flex-col @min-[860px]:flex-row">
          <div className="flex min-w-0 shrink-0 flex-col @min-[860px]:flex-[999_1_520px]">
            {tree.isPending ? (
              <section aria-label="Steps">
                <StateView kind="loading" />
              </section>
            ) : !trace ? (
              <section aria-label="Steps">
                <StateView kind="error" error={tree.error} onRetry={() => void tree.refetch()} />
                {isNotFound(tree.error) ? (
                  <div className="px-5">
                    <Button
                      strong
                      className="-ml-2.5"
                      onClick={() => {
                        // This goes away with the error, so the keyboard waits at the heading.
                        focusPage();
                        void tree.refetch();
                      }}
                    >
                      Try again
                    </Button>
                  </div>
                ) : null}
              </section>
            ) : trace.rows.length === 0 ? (
              <section aria-label="Steps">
                <StateView kind="empty" title="This trace has no steps yet">
                  Runs appear here as soon as they are received.
                </StateView>
              </section>
            ) : (
              <Journey
                key={traceId}
                trace={trace}
                graph={graph}
                selectedId={selectedId}
                workspaceId={workspaceId}
                traceId={traceId}
              />
            )}
          </div>
          <aside
            aria-label="Step detail"
            className="flex min-w-0 flex-col gap-4 bg-panel p-5 @min-[860px]:flex-[1_1_340px] @min-[860px]:overflow-y-auto"
          >
            {/* Selecting a step leaves the focus where it was, so this says what changed. */}
            <output className="sr-only">
              {selectedRow
                ? `Showing ${selectedRow.placeholder ? "not received" : (selectedRow.name ?? "unnamed")}`
                : null}
            </output>
            {trace && selectedId !== null ? (
              <StepLinks
                trace={trace}
                graph={graph}
                stepId={selectedId}
                workspaceId={workspaceId}
                traceId={traceId}
              />
            ) : null}
            <StepDetail
              key={`${traceId}:${selectedId ?? ""}`}
              workspaceId={workspaceId}
              traceId={traceId}
              stepId={selectedId}
              row={selectedRow}
              isAnswer={graph?.root === 0 && trace?.rows[0]?.id === selectedId}
              treeLoaded={trace !== undefined}
            />
          </aside>
        </div>
      </div>
    </>
  );
}
