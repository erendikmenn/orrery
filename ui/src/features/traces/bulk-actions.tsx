import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import {
  type ReactNode,
  createContext,
  useCallback,
  useContext,
  useId,
  useMemo,
  useRef,
  useState,
} from "react";

import { inWorkspace } from "../../api/client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { FormFailure, TextField } from "../../design/field.tsx";
import { MonoValue } from "../../design/values.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { afterDatasetWrite } from "../datasets/queries.ts";
import { itemsKey, queueKey, queuesKey } from "../queues/queries.ts";
import { useDatasetOptions, useQueueOptions } from "../rules/queries.ts";
import { Picker } from "../rules/rule-form.tsx";
import { type TraceRow, isRootless, rootStateWord } from "./trace-row.ts";

type RunQuery = components["schemas"]["RunQuery"];

/** The contract's maxItems of `runs` and `run_ids`, and the largest `max_items`. */
const MAX_RUNS = 1000;

const LINK = "text-ink underline";

const runsWord = (count: number): string =>
  `${count.toLocaleString("en-US")} ${count === 1 ? "run" : "runs"}`;

/** Why the selection cannot be sent, or null when it can. */
export function selectionRefusal(count: number): string | null {
  if (count === 0) {
    return "Select at least one run first.";
  }
  return count > MAX_RUNS
    ? `That is ${count.toLocaleString("en-US")} runs. Select at most 1,000.`
    : null;
}

/** The number typed for "at most", or null unless it is a whole number from 1 to 1,000. */
export function parseLimit(text: string): number | null {
  const value = /^\d+$/.test(text.trim()) ? Number(text.trim()) : Number.NaN;
  return value >= 1 && value <= MAX_RUNS ? value : null;
}

/**
 * Which runs are ticked. Only a row still in the list counts, so what is sent is always
 * something the reader can see and untick. It lives in the page and not the URL: a link
 * cannot carry up to 1,000 ids.
 */
export function useBulkSelection(scope: string) {
  const [selecting, setSelecting] = useState(false);
  const [ticked, setTicked] = useState<ReadonlySet<string>>(() => new Set());
  const [note, setNote] = useState<Note>(null);

  // Another project's ticks and results are not this project's: section 6 of docs/ui.md.
  const [scopeSeen, setScopeSeen] = useState(scope);
  if (scope !== scopeSeen) {
    setScopeSeen(scope);
    setSelecting(false);
    setTicked(new Set());
    setNote(null);
  }

  const toggleSelecting = useCallback(() => {
    setSelecting((on) => !on);
    setTicked(new Set());
    setNote(null);
  }, []);

  const toggleRow = useCallback((id: string) => {
    setNote(null);
    setTicked((current) => {
      const next = new Set(current);
      if (!next.delete(id)) {
        next.add(id);
      }
      return next;
    });
  }, []);

  /** An action is done: its runs are no longer picked, and the note says what happened. */
  const finish = useCallback((added: Added) => {
    setTicked(new Set());
    setNote(added);
  }, []);

  return { selecting, ticked, note, setNote, toggleSelecting, toggleRow, finish };
}

export type BulkSelection = ReturnType<typeof useBulkSelection>;

/**
 * What the checkboxes read. It reaches them around the table and not through the columns,
 * for the reason ReadAt does: a new column would remount every row at each tick.
 */
const Ticks = createContext<Pick<BulkSelection, "ticked" | "toggleRow">>({
  ticked: new Set(),
  toggleRow: () => {},
});

export const TicksProvider = Ticks.Provider;

function TickBox({ row }: { row: TraceRow }) {
  const { ticked, toggleRow } = useContext(Ticks);
  // Its head's payload is a child's, so a rootless trace cannot be copied or reviewed.
  if (isRootless(row)) {
    return (
      <span className="inline-flex size-11 items-center justify-center">
        <input
          type="checkbox"
          disabled
          className="accent-ink"
          aria-label={`Select ${row.name ?? "unnamed"}: not available, ${rootStateWord(row.rootState)}`}
          title="A trace without a root cannot be selected."
        />
      </span>
    );
  }
  return (
    <label className="inline-flex size-11 cursor-pointer items-center justify-center">
      <input
        type="checkbox"
        className="accent-ink"
        aria-label={`Select ${row.name ?? "unnamed"}, started ${new Date(row.startedAt).toLocaleString("en-US")}`}
        checked={ticked.has(row.runId)}
        onChange={() => toggleRow(row.runId)}
      />
    </label>
  );
}

export const SELECT_COLUMN = {
  id: "select",
  header: "Select",
  cell: (row: TraceRow) => <TickBox row={row} />,
};

/** A column of 44 px and the gap after it, ahead of the table's own columns. */
export const SELECT_TEMPLATE = "44px";
export const SELECT_WIDTH = 56;

/** The frame of both forms: mutations never retry, so a failure keeps the form and its input. */
function AddForm({
  title,
  confirmLabel,
  busy,
  error,
  onSubmit,
  onClose,
  children,
}: {
  title: string;
  confirmLabel: string;
  busy: boolean;
  error: unknown;
  onSubmit: () => void;
  onClose: () => void;
  children: ReactNode;
}) {
  const submitButton = useRef<HTMLButtonElement>(null);
  return (
    <Dialog title={title} onClose={onClose} busy={busy}>
      <form
        noValidate
        className="flex flex-col gap-3"
        onSubmit={(event) => {
          event.preventDefault();
          onSubmit();
        }}
      >
        {children}
        <FormFailure
          error={error}
          onRetry={() => {
            // Try again goes away once pressed, so the keyboard waits on the button beside it.
            submitButton.current?.focus();
            onSubmit();
          }}
        />
        <div className="flex flex-wrap justify-end gap-2">
          <Button aria-disabled={busy} onClick={() => !busy && onClose()}>
            Cancel
          </Button>
          <Button ref={submitButton} strong type="submit" aria-disabled={busy}>
            {busy ? "Adding ..." : confirmLabel}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

type Added =
  | { kind: "dataset"; datasetId: string; name: string; count: number; version: number }
  | { kind: "queue"; queueId: string; name: string; count: number; reachedLimit: boolean };

type Note = string | Added | null;

/** What the last action did, or why it could not be done. Links lead to where the runs went. */
function NoteText({ note, workspaceId }: { note: Note; workspaceId: string }) {
  if (note === null || typeof note === "string") {
    return note;
  }
  if (note.kind === "dataset") {
    return (
      <>
        Added {runsWord(note.count)} to{" "}
        <Link
          to="/w/$workspaceId/datasets/$datasetId"
          params={{ workspaceId, datasetId: note.datasetId }}
          className={LINK}
        >
          {note.name}
        </Link>{" "}
        as version <MonoValue>{note.version}</MonoValue>.
      </>
    );
  }
  if (note.count === 0) {
    return "No run matched, so nothing was added.";
  }
  return (
    <>
      {runsWord(note.count)} {note.count === 1 ? "is" : "are"} in{" "}
      <Link
        to="/w/$workspaceId/queues/$queueId"
        params={{ workspaceId, queueId: note.queueId }}
        className={LINK}
      >
        {note.name}
      </Link>
      .{note.reachedLimit ? " That is the limit: more may match." : ""}
    </>
  );
}

function AddToDatasetDialog({
  workspaceId,
  runs,
  onClose,
  onDone,
}: {
  workspaceId: string;
  runs: TraceRow[];
  onClose: () => void;
  onDone: (added: Added) => void;
}) {
  const queryClient = useQueryClient();
  const list = useDatasetOptions(workspaceId, true);
  const [datasetId, setDatasetId] = useState("");
  const [unchosen, setUnchosen] = useState(false);
  const running = runs.filter((row) => row.status === "pending").length;

  const add = useMutation({
    mutationFn: (id: string) =>
      inWorkspace(workspaceId).post("/datasets/{dataset_id}/examples/from-runs", {
        path: { dataset_id: id },
        body: {
          runs: runs.map((row) => ({ run_id: row.runId, trace_id: row.traceId })),
          use_outputs_as_reference: true,
        },
      }),
    onSuccess: (result, id) => {
      afterDatasetWrite(queryClient, workspaceId, id);
      onDone({
        kind: "dataset",
        datasetId: id,
        name: list.options.find((option) => option.id === id)?.name ?? "the dataset",
        count: result.example_ids.length,
        version: result.version,
      });
    },
  });

  const submit = () => {
    if (add.isPending) {
      return;
    }
    setUnchosen(datasetId === "");
    if (datasetId !== "") {
      add.mutate(datasetId);
    }
  };

  return (
    <AddForm
      title="Add to dataset"
      confirmLabel="Add to dataset"
      busy={add.isPending}
      error={add.error}
      onSubmit={submit}
      onClose={onClose}
    >
      <p>
        {runs.length === 1 ? "The run becomes" : `Each of the ${runsWord(runs.length)} becomes`} one
        example, in one new version.
      </p>
      {running > 0 ? (
        <p className="text-muted">
          {runsWord(running)} still running: an example keeps only what has arrived so far.
        </p>
      ) : null}
      <Picker
        focusWhenReady
        label="Dataset"
        list={list}
        value={datasetId}
        error={unchosen ? "Choose a dataset." : null}
        empty={
          <>
            This workspace has no datasets yet.{" "}
            <Link to="/w/$workspaceId/datasets" params={{ workspaceId }} className={LINK}>
              Datasets
            </Link>
            .
          </>
        }
        onChange={(id) => {
          setDatasetId(id);
          setUnchosen(false);
        }}
      />
    </AddForm>
  );
}

type Scope = "selection" | "matching";

/** Which runs "all matching" reaches, which docs/ui.md section 8 narrows on the traces view. */
export type BulkSource = "traces" | "root runs" | "every run";

const ALL_MATCHING_WORDS: Record<BulkSource, string> = {
  "every run":
    "Every run this list's search, filters and range match, in this list's order, up to the limit.",
  "root runs":
    "Every root run this list's search, filters and range match, in this list's order, up to the limit. Traces without a root are not added.",
  traces:
    "The root runs that themselves match this list's search, filters and range, in this list's order, up to the limit. A trace listed only because a run below its root matches is not added, and neither is a trace without a root.",
};

function AddToQueueDialog({
  workspaceId,
  runs,
  matching,
  source,
  onClose,
  onDone,
}: {
  workspaceId: string;
  runs: TraceRow[];
  matching: () => RunQuery;
  source: BulkSource;
  onClose: () => void;
  onDone: (added: Added) => void;
}) {
  const queryClient = useQueryClient();
  const list = useQueueOptions(workspaceId, true);
  const refusal = selectionRefusal(runs.length);
  const [scope, setScope] = useState<Scope>(refusal === null ? "selection" : "matching");
  const [queueId, setQueueId] = useState("");
  const [unchosen, setUnchosen] = useState(false);
  const [limitText, setLimitText] = useState(String(MAX_RUNS));
  const [badLimit, setBadLimit] = useState(false);
  const group = useId();

  const add = useMutation({
    mutationFn: ({ id, limit }: { id: string; limit: number | null }) =>
      inWorkspace(workspaceId).post("/annotation-queues/{queue_id}/items", {
        path: { queue_id: id },
        body:
          limit === null
            ? { run_ids: runs.map((row) => row.runId) }
            : { run_filter: matching(), max_items: limit },
      }),
    onSuccess: ({ items }, { id, limit }) => {
      void queryClient.invalidateQueries({ queryKey: itemsKey(workspaceId, id) });
      void queryClient.invalidateQueries({ queryKey: queueKey(workspaceId, id) });
      void queryClient.invalidateQueries({ queryKey: queuesKey(workspaceId) });
      onDone({
        kind: "queue",
        queueId: id,
        name: list.options.find((option) => option.id === id)?.name ?? "the review queue",
        count: items.length,
        reachedLimit: limit !== null && items.length >= limit,
      });
    },
  });

  const submit = () => {
    if (add.isPending) {
      return;
    }
    const limit = scope === "matching" ? parseLimit(limitText) : null;
    const limitRefused = scope === "matching" && limit === null;
    setUnchosen(queueId === "");
    setBadLimit(limitRefused);
    if (queueId !== "" && !limitRefused) {
      add.mutate({ id: queueId, limit });
    }
  };

  return (
    <AddForm
      title="Add to review queue"
      confirmLabel="Add to review queue"
      busy={add.isPending}
      error={add.error}
      onSubmit={submit}
      onClose={onClose}
    >
      {runs.length > 0 ? (
        <fieldset className="flex flex-col">
          <legend className="text-label text-muted">Runs to add</legend>
          <label className="flex min-h-11 items-center gap-2">
            <input
              type="radio"
              name={group}
              className="accent-ink"
              checked={scope === "selection"}
              disabled={refusal !== null}
              onChange={() => setScope("selection")}
            />
            The {runsWord(runs.length)} selected
          </label>
          {refusal === null ? null : <p className="text-muted">{refusal}</p>}
          <label className="flex min-h-11 items-center gap-2">
            <input
              type="radio"
              name={group}
              className="accent-ink"
              checked={scope === "matching"}
              onChange={() => setScope("matching")}
            />
            All matching
          </label>
        </fieldset>
      ) : null}
      {scope === "matching" ? (
        <>
          <p>{ALL_MATCHING_WORDS[source]}</p>
          <TextField
            label="At most"
            inputMode="numeric"
            mono
            value={limitText}
            hint="1 to 1,000 runs."
            error={badLimit ? "Enter a whole number from 1 to 1,000." : null}
            onChange={(event) => {
              setLimitText(event.target.value);
              setBadLimit(false);
            }}
          />
        </>
      ) : null}
      <p className="text-muted">A run already in the queue keeps its review state.</p>
      <Picker
        label="Review queue"
        list={list}
        value={queueId}
        error={unchosen ? "Choose a review queue." : null}
        empty={
          <>
            This workspace has no review queues yet.{" "}
            <Link to="/w/$workspaceId/queues" params={{ workspaceId }} className={LINK}>
              Review queues
            </Link>
            .
          </>
        }
        onChange={(id) => {
          setQueueId(id);
          setUnchosen(false);
        }}
      />
    </AddForm>
  );
}

/** docs/ui.md section 7.3: what a Select toggle offers for the runs ticked in the table. */
export function BulkActions({
  workspaceId,
  bulk,
  rows,
  shown,
  matching,
  source,
}: {
  workspaceId: string;
  bulk: BulkSelection;
  /** The list on screen; only its ticked rows are sent. */
  rows: TraceRow[];
  /** Select is on and the table has rows. */
  shown: boolean;
  /** The query of the list on screen, for "all matching". */
  matching: () => RunQuery;
  /** Which rows the list holds, so "all matching" says what it reaches. */
  source: BulkSource;
}) {
  // A form keeps the runs it opened with: a refetch behind it must not change what it sends.
  const [form, setForm] = useState<{ kind: "dataset" | "queue"; runs: TraceRow[] } | null>(null);
  const selected = useMemo(
    // A run ticked in the runs view can come back as the head of a rootless trace.
    () => rows.filter((row) => !isRootless(row) && bulk.ticked.has(row.runId)),
    [rows, bulk.ticked],
  );
  const count = selected.length;
  const refusal = selectionRefusal(count);
  const done = (added: Added) => {
    setForm(null);
    bulk.finish(added);
  };

  return (
    <>
      {shown ? (
        <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-1 text-muted">
          <output>
            <MonoValue>{count.toLocaleString("en-US")}</MonoValue> selected
          </output>
          <Button
            aria-disabled={refusal !== null}
            onClick={() => {
              if (refusal === null) {
                bulk.setNote(null);
                setForm({ kind: "dataset", runs: selected });
              } else {
                bulk.setNote(refusal);
              }
            }}
          >
            Add to dataset
          </Button>
          <Button
            onClick={() => {
              bulk.setNote(null);
              setForm({ kind: "queue", runs: selected });
            }}
          >
            Add to review queue
          </Button>
          {rows.some(isRootless) ? <span>Traces without a root cannot be selected.</span> : null}
        </div>
      ) : null}
      <LiveNote className="px-5 pt-1 wrap-anywhere text-muted">
        {bulk.note === null ? null : <NoteText note={bulk.note} workspaceId={workspaceId} />}
      </LiveNote>
      {form?.kind === "dataset" ? (
        <AddToDatasetDialog
          workspaceId={workspaceId}
          runs={form.runs}
          onClose={() => setForm(null)}
          onDone={done}
        />
      ) : null}
      {form?.kind === "queue" ? (
        <AddToQueueDialog
          workspaceId={workspaceId}
          runs={form.runs}
          matching={matching}
          source={source}
          onClose={() => setForm(null)}
          onDone={done}
        />
      ) : null}
    </>
  );
}
