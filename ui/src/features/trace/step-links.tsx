import { Link } from "@tanstack/react-router";
import { type ReactNode, useMemo } from "react";

import { type FlowGraph, nodesOf } from "./flow-model.ts";
import type { StepRow, TraceModel } from "./trace-model.ts";

type Owner = { workspaceId: string; traceId: string };

function StepTo({
  stepId,
  workspaceId,
  traceId,
  children,
}: Owner & { stepId: string | undefined; children: ReactNode }) {
  const look = "flex min-h-11 min-w-11 items-center justify-center rounded-md px-2.5 font-medium";
  return stepId === undefined ? (
    <span aria-disabled="true" className={`${look} text-muted`}>
      {children}
    </span>
  ) : (
    <Link
      to="/w/$workspaceId/traces/$traceId"
      params={{ workspaceId, traceId }}
      search={{ step: stepId }}
      replace
      className={`${look} text-mark hover:bg-hover`}
    >
      {children}
    </Link>
  );
}

/**
 * Where to go from a step: the other calls of its place in the flow, and, from a step that
 * only passes a failure on, the step it began in.
 */
export function StepLinks({
  trace,
  graph,
  stepId,
  ...owner
}: Owner & { trace: TraceModel; graph: FlowGraph | null; stepId: string }) {
  const { rows, originId } = trace;
  const index = useMemo(() => rows.findIndex((row) => row.id === stepId), [rows, stepId]);
  const calls = useMemo(
    () => (graph ? nodesOf(graph).find((node) => node.calls.includes(index))?.calls : null) ?? [],
    [graph, index],
  );
  const row = rows[index];
  const originIndex = rows.findIndex((candidate) => candidate.id === originId);
  const passesOn = row?.status === "error" && index < originIndex && originIndex < row.subtreeEnd;
  const place = calls.indexOf(index);
  const idOf = (call: number | undefined) =>
    call === undefined ? undefined : (rows[call] as StepRow).id;
  if (!passesOn && calls.length < 2) {
    return null;
  }
  return (
    <div className="flex flex-col gap-2">
      {passesOn ? (
        <div className="flex flex-wrap items-center gap-x-2 rounded-lg bg-soft py-1 pr-1 pl-3">
          <span className="font-medium text-accent">
            Broke in {rows[originIndex]?.name ?? "unnamed"}
          </span>
          <span className="ml-auto">
            <StepTo stepId={originId ?? undefined} {...owner}>
              Go there
            </StepTo>
          </span>
        </div>
      ) : null}
      {calls.length > 1 ? (
        <nav aria-label="Calls of this step" className="-ml-2.5 flex items-center">
          <StepTo stepId={idOf(calls[place - 1])} {...owner}>
            Previous
          </StepTo>
          <span className="px-1 text-muted">
            Call {place + 1} of {calls.length}
          </span>
          <StepTo stepId={idOf(calls[place + 1])} {...owner}>
            Next
          </StepTo>
        </nav>
      ) : null}
    </div>
  );
}
