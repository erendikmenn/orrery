import { Link } from "@tanstack/react-router";
import { type ReactNode, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import type { JsonLine } from "../../api/json-lossless.ts";
import { Button } from "../../design/button.tsx";
import { MISSING, formatBytes, formatDuration, formatTokens } from "../../design/format.ts";
import { JsonView } from "../../design/json-view.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { statusOf } from "../../design/status-text.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import type { DecodedRun, PayloadField, PayloadSource } from "../../workers/decoders.ts";
import { errorText } from "../../workers/decoders.ts";
import { ReplaySection } from "../replay/replay-section.tsx";
import { FeedbackSection } from "./feedback-section.tsx";
import { ReadableView } from "./readable-view.tsx";
import { RerunSection } from "./rerun-section.tsx";
import { StepActions } from "./step-actions.tsx";
import type { StepRow } from "./trace-model.ts";
import { useFullPayload, useRun } from "./use-trace.ts";
import { VerdictSection } from "./verdict-section.tsx";
import { Refusal } from "./write-state.tsx";

const SECTION_HEAD = "text-label font-medium text-muted";

function Section({ title, children }: { title: string; children: ReactNode }) {
  return (
    <section className="flex flex-col gap-1.5">
      <h3 className={SECTION_HEAD}>{title}</h3>
      {children}
    </section>
  );
}

function Fact({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-label text-muted">{label}</dt>
      <dd className="wrap-anywhere">
        <MonoValue>{children}</MonoValue>
      </dd>
    </div>
  );
}

function Absent({ children }: { children: ReactNode }) {
  return <span className="text-muted">{children}</span>;
}

/** A preview is plain text: it stops at 8 KiB, so it is not JSON in general. */
function PlainPreview({ text, label }: { text: string; label: string }) {
  return (
    // A labelled tab stop: the keyboard reaches what scrolls here only through this.
    <pre
      // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the text itself is the pre
      role="group"
      aria-label={label}
      // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={0}
      className="max-h-96 overflow-auto font-mono text-label leading-[1.55] wrap-anywhere whitespace-pre-wrap"
    >
      {text}
    </pre>
  );
}

type OwnerProps = { workspaceId: string; traceId: string; runId: string };

/** One payload of a step: read out, or its start and a way to the rest. */
export function PayloadBlock({
  field,
  title,
  source,
  empty,
  workspaceId,
  traceId,
  runId,
}: OwnerProps & {
  field: PayloadField;
  title: string;
  source: PayloadSource | undefined;
  empty: ReactNode;
}) {
  // The size of the value when it was asked for; null until it is. The stored value of a
  // running step can grow, and only the reader decides to fetch it again.
  const [askedSize, setAskedSize] = useState<number | null>(null);
  const asked = askedSize !== null;
  const block = useRef<HTMLDivElement>(null);
  const full = useFullPayload(workspaceId, traceId, runId, field, asked);
  if (source === undefined) {
    return <Absent>{empty}</Absent>;
  }
  if (source.kind === "inline") {
    return (
      <ReadableView
        value={source.value}
        label={title}
        json={<JsonView lines={source.lines} label={title} />}
      />
    );
  }
  return (
    // Load goes away once pressed: the keyboard waits here, whatever replaces it.
    <div ref={block} tabIndex={-1} className="flex flex-col gap-2">
      {full.isSuccess ? (
        <>
          <JsonView lines={full.data} label={title} />
          {source.sizeBytes !== askedSize ? (
            <>
              <p className="text-muted">This value has changed since it was loaded.</p>
              <div>
                <Button
                  className="-ml-2.5"
                  onClick={() => {
                    block.current?.focus();
                    setAskedSize(source.sizeBytes);
                    void full.refetch();
                  }}
                >
                  Load the current value, {formatBytes(source.sizeBytes)}
                </Button>
              </div>
            </>
          ) : null}
        </>
      ) : (
        <>
          {source.preview ? (
            <PlainPreview text={source.preview} label={`${title}, start of the value`} />
          ) : null}
          <p className="text-muted">
            This value is stored apart{source.preview ? ", and this is its start" : ""}.
          </p>
          {asked && full.isPending ? <StateView kind="loading" /> : null}
          {full.isError ? (
            <StateView kind="error" error={full.error} onRetry={() => void full.refetch()} />
          ) : null}
          {asked && (full.isPending || full.isError) ? null : (
            <div>
              <Button
                strong
                className="-ml-2.5"
                onClick={() => {
                  block.current?.focus();
                  setAskedSize(source.sizeBytes);
                }}
              >
                Load the full value, {formatBytes(source.sizeBytes)}
              </Button>
            </div>
          )}
        </>
      )}
    </div>
  );
}

function ErrorBlock({
  source,
  workspaceId,
  traceId,
  runId,
}: OwnerProps & { source: PayloadSource | undefined }) {
  const [asked, setAsked] = useState(false);
  const block = useRef<HTMLDivElement>(null);
  const full = useFullPayload(workspaceId, traceId, runId, "error", asked);
  if (source === undefined) {
    return null;
  }
  const text = errorText(source);
  if (source.kind === "inline" && text === null) {
    return null;
  }
  const shown =
    text ??
    (full.isSuccess
      ? full.data.map((line) => line.text).join("\n")
      : source.kind === "offloaded"
        ? (source.preview ?? "")
        : "");
  return (
    // Load goes away once pressed: the keyboard waits here, as for any offloaded value.
    <div ref={block} tabIndex={-1} className="flex flex-col gap-2">
      <div className="rounded-md bg-soft px-3 py-2.5 font-mono text-label wrap-anywhere whitespace-pre-wrap text-accent">
        {shown}
      </div>
      {source.kind === "offloaded" && !full.isSuccess ? (
        <div>
          {full.isError ? (
            <StateView kind="error" error={full.error} onRetry={() => void full.refetch()} />
          ) : (
            <Button
              strong
              className="-ml-2.5"
              waiting={asked}
              onClick={() => {
                block.current?.focus();
                setAsked(true);
              }}
            >
              {asked ? "Loading ..." : `Load the full error, ${formatBytes(source.sizeBytes)}`}
            </Button>
          )}
        </div>
      ) : null}
    </div>
  );
}

function LinesSection({ title, lines }: { title: string; lines: JsonLine[] | null }) {
  return lines === null ? null : (
    <Section title={title}>
      <JsonView lines={lines} label={title} />
    </Section>
  );
}

function Download({ workspaceId, traceId, runId, name }: OwnerProps & { name: string }) {
  const [state, setState] = useState<{ pending: boolean; error: unknown }>({
    pending: false,
    error: null,
  });
  const run = async () => {
    setState({ pending: true, error: null });
    try {
      const blob = await inWorkspace(workspaceId).getBlob("/runs/{run_id}/attachments/{name}", {
        path: { run_id: runId, name },
        query: { trace_id: traceId },
      });
      const url = URL.createObjectURL(blob);
      const link = document.createElement("a");
      link.href = url;
      link.download = name;
      link.click();
      URL.revokeObjectURL(url);
      setState({ pending: false, error: null });
    } catch (error) {
      setState({ pending: false, error });
    }
  };
  return (
    <div className="flex min-w-0 flex-col items-end">
      <Button waiting={state.pending} onClick={() => void run()}>
        {state.pending ? "Downloading ..." : "Download"}
      </Button>
      {state.error ? <Refusal error={state.error} /> : null}
    </div>
  );
}

function More({
  run,
  readAt,
  workspaceId,
  traceId,
}: {
  run: DecodedRun;
  readAt: number;
  workspaceId: string;
  traceId: string;
}) {
  const owner = { workspaceId, traceId, runId: run.id };
  const extra = run.payloads.extra;
  return (
    <details className="group">
      {/* `flex` removes the native marker, so the mark of a fold line stands in for it. */}
      <summary className="flex min-h-11 cursor-pointer items-center font-medium text-muted before:mr-1 before:content-['▸'] group-open:before:content-['▾'] hover:text-ink">
        More
      </summary>
      <div className="flex flex-col gap-4 pt-2">
        <Section title="Tags">
          {run.tags.length > 0 ? (
            <MonoValue>{run.tags.join(", ")}</MonoValue>
          ) : (
            <Absent>{MISSING}</Absent>
          )}
        </Section>
        {run.metadataLines ? (
          <LinesSection title="Metadata" lines={run.metadataLines} />
        ) : (
          <Section title="Metadata">
            {Object.keys(run.metadata).length > 0 ? (
              <>
                <p className="text-muted">
                  The index of metadata, cut at 1,024 bytes.
                  {extra?.kind === "offloaded" ? " The full value is in Extra below." : ""}
                </p>
                <PlainPreview text={JSON.stringify(run.metadata, null, 2)} label="Metadata index" />
              </>
            ) : (
              <Absent>{MISSING}</Absent>
            )}
          </Section>
        )}
        {extra?.kind === "offloaded" ? (
          <Section title="Extra">
            <PayloadBlock field="extra" title="Extra" source={extra} empty={MISSING} {...owner} />
          </Section>
        ) : null}
        <LinesSection title="Usage" lines={run.usageLines} />
        <Section title="Events">
          <PayloadBlock
            field="events"
            title="Events"
            source={run.payloads.events}
            empty={MISSING}
            {...owner}
          />
        </Section>
        <LinesSection title="Attributes" lines={run.attributeLines} />
        <Section title="Serialized">
          <PayloadBlock
            field="serialized"
            title="Serialized"
            source={run.payloads.serialized}
            empty={MISSING}
            {...owner}
          />
        </Section>
        {run.links && run.links.length > 0 ? (
          <Section title="Span links">
            <ul className="flex flex-col">
              {run.links.map((link) => (
                <li key={`${link.trace_id}:${link.run_id}`}>
                  <Link
                    to="/w/$workspaceId/traces/$traceId"
                    params={{ workspaceId, traceId: link.trace_id }}
                    search={{ step: link.run_id }}
                    className="inline-flex min-h-11 items-center font-mono text-label wrap-anywhere text-ink underline"
                  >
                    {link.run_id}
                  </Link>
                </li>
              ))}
            </ul>
          </Section>
        ) : null}
        {run.attachments && run.attachments.length > 0 ? (
          <Section title="Attachments">
            <ul className="flex flex-col gap-1">
              {run.attachments.map((attachment) => (
                <li key={attachment.name} className="flex items-center justify-between gap-2">
                  <span className="min-w-0 wrap-anywhere">
                    {attachment.name}{" "}
                    <span className="text-muted">
                      {attachment.content_type}, {formatBytes(attachment.size_bytes)}
                    </span>
                  </span>
                  <Download name={attachment.name} {...owner} />
                </li>
              ))}
            </ul>
          </Section>
        ) : null}
        <Section title="First token">
          <TimeAgo value={run.first_token_time} now={readAt} />
        </Section>
        <Section title="Identifiers">
          <dl className="flex flex-col gap-1">
            <Fact label="Run">{run.id}</Fact>
            <Fact label="Trace">{run.trace_id}</Fact>
            <Fact label="Parent">{run.parent_run_id ?? MISSING}</Fact>
            <Fact label="OpenTelemetry trace">{run.otel_trace_id ?? MISSING}</Fact>
            <Fact label="OpenTelemetry span">{run.otel_span_id ?? MISSING}</Fact>
          </dl>
        </Section>
      </div>
    </details>
  );
}

function PanelBody({
  run,
  readAt,
  isAnswer,
  workspaceId,
  traceId,
}: {
  run: DecodedRun;
  readAt: number;
  isAnswer: boolean;
  workspaceId: string;
  traceId: string;
}) {
  const running = run.status === "pending";
  const { word, attention } = statusOf(run.status);
  const owner = { workspaceId, traceId, runId: run.id };
  return (
    <>
      <div>
        <h2 className="text-heading font-semibold wrap-anywhere">{run.name ?? "unnamed"}</h2>
        <span className="text-muted">
          {run.run_type ?? "run"} ·{" "}
          <span className={attention ? "font-medium text-accent" : ""}>{word}</span>
        </span>
      </div>
      <dl className="grid grid-cols-3 gap-3">
        <Fact label="Duration">{running ? "running" : formatDuration(run.latency_ms)}</Fact>
        <Fact label="Tokens">{formatTokens(run.total_tokens)}</Fact>
        <Fact label="Model">{run.model ?? MISSING}</Fact>
      </dl>
      {running ? (
        <p className="text-muted">
          Last event <TimeAgo value={run.last_received_at} now={readAt} />
        </p>
      ) : null}
      <ErrorBlock source={run.payloads.error} {...owner} />
      <Section title="Input">
        <PayloadBlock
          field="inputs"
          title="Input"
          source={run.payloads.inputs}
          empty={MISSING}
          {...owner}
        />
      </Section>
      <Section title="Output">
        <PayloadBlock
          field="outputs"
          title="Output"
          source={run.payloads.outputs}
          empty={running ? "No output yet" : MISSING}
          {...owner}
        />
      </Section>
      {/* A verdict is of what came out, so a step still running has none to give. */}
      {running ? null : <VerdictSection key={run.id} isAnswer={isAnswer} {...owner} />}
      {running ? null : <RerunSection key={`again-${run.id}`} run={run} {...owner} />}
      {running ? null : (
        <ReplaySection key={`replay-${run.id}`} run={run} readAt={readAt} {...owner} />
      )}
      <FeedbackSection workspaceId={workspaceId} traceId={traceId} runId={run.id} />
      {/* A running step has no merged output to copy, so its actions wait until it ends. */}
      {running ? null : <StepActions workspaceId={workspaceId} traceId={traceId} runId={run.id} />}
      <More run={run} readAt={readAt} workspaceId={workspaceId} traceId={traceId} />
    </>
  );
}

export function StepDetail({
  workspaceId,
  traceId,
  stepId,
  row,
  isAnswer = false,
  treeLoaded,
}: {
  workspaceId: string;
  traceId: string;
  stepId: string | null;
  row: StepRow | null;
  /** It is the root: what it gave back is the answer of the trace. */
  isAnswer?: boolean;
  treeLoaded: boolean;
}) {
  const isPlaceholder = row?.placeholder === true;
  const read = useRun(workspaceId, traceId, stepId, !isPlaceholder);
  const data = read.data;

  if (stepId === null) {
    return <Absent>{treeLoaded ? "No step to show." : ""}</Absent>;
  }
  if (isPlaceholder) {
    return (
      <>
        <h2 className="text-heading font-semibold">not received</h2>
        <p className="text-muted">
          This parent is known from its children, but its own run has not arrived.
        </p>
      </>
    );
  }
  return (
    <>
      {treeLoaded && row === null ? (
        <p className="rounded-md bg-sel px-3 py-2.5">
          This step is not in the tree of this trace, so it is opened on its own.
        </p>
      ) : null}
      {row?.note ? (
        <p className="text-muted">{row.note} (the stored data is what is wrong).</p>
      ) : null}
      {read.isError && data ? (
        <StaleNote error={read.error} onRetry={() => void read.refetch()} />
      ) : null}
      {data ? (
        <PanelBody
          run={data.run}
          readAt={data.readAt}
          isAnswer={isAnswer}
          workspaceId={workspaceId}
          traceId={traceId}
        />
      ) : read.isPending ? (
        <StateView kind="loading" />
      ) : (
        <StateView kind="error" error={read.error} onRetry={() => void read.refetch()} />
      )}
    </>
  );
}
