import { useMutation, useQuery } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import { Button } from "../../design/button.tsx";
import { FIELD, Field } from "../../design/field.tsx";
import { StateView } from "../../design/state-view.tsx";
import { useTraceFeedback } from "./use-trace.ts";
import { verdictsOf } from "./verdict.ts";
import { Refusal, Sending } from "./write-state.tsx";

const LIST_LIMIT = 200;

type Option = { id: string; name: string };
type ActionProps = { workspaceId: string; traceId: string; runId: string };

/** What the form picks from, and how it names it. */
export type Picker = {
  label: string;
  fieldLabel: string;
  queryKey: string;
  list: (workspaceId: string, signal: AbortSignal) => Promise<Option[]>;
  emptyText: string;
};

type Choice = Picker & {
  send: (
    workspaceId: string,
    targetId: string,
    traceId: string,
    runId: string,
    expected: string | null,
  ) => Promise<unknown>;
};

/** The expected answer in the shape of what the step gave back, when that is one named text. */
function referenceOf(outputs: unknown, expected: string): Record<string, unknown> {
  const names = outputs !== null && typeof outputs === "object" ? Object.keys(outputs) : [];
  const [only] = names;
  return { [names.length === 1 && only !== undefined ? only : "output"]: expected };
}

const DATASET: Choice = {
  label: "Add to dataset",
  fieldLabel: "Dataset",
  queryKey: "datasets",
  emptyText: "This workspace has no datasets yet.",
  list: async (workspaceId, signal) => {
    const page = await inWorkspace(workspaceId).get("/datasets", {
      query: { limit: LIST_LIMIT },
      signal,
    });
    return page.items.map((item) => ({ id: item.id, name: item.name }));
  },
  send: async (workspaceId, datasetId, traceId, runId, expected) => {
    const api = inWorkspace(workspaceId);
    const added = await api.post("/datasets/{dataset_id}/examples/from-runs", {
      path: { dataset_id: datasetId },
      body: { runs: [{ run_id: runId, trace_id: traceId }], use_outputs_as_reference: true },
    });
    const [exampleId] = added.example_ids;
    if (expected === null || exampleId === undefined) {
      return;
    }
    // What the step gave back was not wanted, so what was wanted is the reference.
    const path = { dataset_id: datasetId, example_id: exampleId };
    const example = await api.get("/datasets/{dataset_id}/examples/{example_id}", { path });
    await api.patch("/datasets/{dataset_id}/examples/{example_id}", {
      path,
      body: { outputs: referenceOf(example.outputs, expected) },
      contentType: "application/merge-patch+json",
    });
  },
};

export const REVIEW_QUEUES: Picker = {
  label: "Add to review queue",
  fieldLabel: "Review queue",
  queryKey: "queues",
  emptyText: "This workspace has no review queues yet.",
  list: async (workspaceId, signal) => {
    const page = await inWorkspace(workspaceId).get("/annotation-queues", {
      query: { limit: LIST_LIMIT },
      signal,
    });
    return page.items.map((item) => ({ id: item.id, name: item.name }));
  },
};

const QUEUE: Choice = {
  ...REVIEW_QUEUES,
  send: (workspaceId, queueId, _traceId, runId) =>
    inWorkspace(workspaceId).post("/annotation-queues/{queue_id}/items", {
      path: { queue_id: queueId },
      body: { run_ids: [runId] },
    }),
};

/** Picks where something goes and sends it: `send` is given what was picked. */
export function ActionForm({
  choice,
  workspaceId,
  send,
  note,
  onDone,
}: {
  choice: Picker;
  workspaceId: string;
  send: (targetId: string) => Promise<unknown>;
  /** What sending does beyond its label. */
  note?: string | null;
  onDone: (added: string) => void;
}) {
  const [target, setTarget] = useState("");
  const options = useQuery({
    queryKey: workspaceKey(workspaceId, choice.queryKey, "options"),
    queryFn: ({ signal }) => choice.list(workspaceId, signal),
  });
  const items = options.data ?? [];
  const chosen = target === "" ? items[0]?.id : target;

  const add = useMutation({
    mutationFn: send,
    onSuccess: () => onDone(items.find((item) => item.id === chosen)?.name ?? ""),
  });

  const submitButton = useRef<HTMLButtonElement>(null);
  const holder = useRef<HTMLDivElement>(null);
  const formReady = !options.isPending && !options.isError && items.length > 0;

  // This opened by replacing a button, and the list it needs may still be on its way:
  // the keyboard waits here until there is something to go to.
  useEffect(() => {
    if (document.activeElement === document.body) {
      holder.current?.focus();
    }
    // oxlint-disable-next-line react/exhaustive-effect-dependencies -- the change is when what held the keyboard is replaced
  }, [formReady]);

  const submit = () => {
    if (chosen !== undefined && !add.isPending) {
      add.mutate(chosen);
    }
  };

  if (!formReady) {
    return (
      <div ref={holder} tabIndex={-1} className="flex flex-col gap-2">
        {options.isPending ? (
          <StateView kind="loading" />
        ) : options.isError ? (
          <StateView kind="error" error={options.error} onRetry={() => void options.refetch()} />
        ) : (
          <span className="text-muted">{choice.emptyText}</span>
        )}
        <div>
          <Button className="-ml-2.5" onClick={() => onDone("")}>
            Cancel
          </Button>
        </div>
      </div>
    );
  }
  return (
    <div ref={holder} tabIndex={-1}>
      <form
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
        className="flex flex-col gap-3 rounded-md bg-bg p-3"
      >
        <Field label={choice.fieldLabel}>
          <select
            value={chosen}
            onChange={(event) => setTarget(event.target.value)}
            className={FIELD}
          >
            {items.map((item) => (
              <option key={item.id} value={item.id}>
                {item.name}
              </option>
            ))}
          </select>
        </Field>
        {note ? <p className="text-muted">{note}</p> : null}
        {add.isError ? (
          <Refusal
            error={add.error}
            onRetry={() => {
              // Try again goes away once pressed, so the keyboard waits on the submit button.
              submitButton.current?.focus();
              submit();
            }}
          />
        ) : null}
        <div className="flex flex-wrap items-center gap-2">
          <Button
            ref={submitButton}
            strong
            type="submit"
            waiting={add.isPending}
            className="-ml-2.5"
          >
            {choice.label}
          </Button>
          <Button waiting={add.isPending} onClick={() => onDone("")}>
            Cancel
          </Button>
          <Sending pending={add.isPending} />
        </div>
      </form>
    </div>
  );
}

/** docs/ui.md section 7.4: copy this step into a dataset, or queue it for review. */
export function StepActions({ workspaceId, traceId, runId }: ActionProps) {
  const feedback = useTraceFeedback(workspaceId, traceId);
  const verdict = verdictsOf(feedback.data?.pages.flatMap((page) => page.items) ?? []).get(runId);
  const expected = verdict && !verdict.wanted ? verdict.expected : null;
  const [open, setOpen] = useState<Choice | null>(null);
  const [added, setAdded] = useState<string | null>(null);
  const datasetButton = useRef<HTMLButtonElement>(null);
  const queueButton = useRef<HTMLButtonElement>(null);
  const handBack = useRef<Choice | null>(null);

  // The form goes away, so the keyboard returns to the button that opened it.
  useEffect(() => {
    if (open === null && handBack.current !== null) {
      (handBack.current === DATASET ? datasetButton : queueButton).current?.focus();
      handBack.current = null;
    }
  }, [open]);

  const finish = (name: string) => {
    handBack.current = open;
    setOpen(null);
    setAdded(name === "" ? null : name);
  };

  return (
    <section className="flex flex-col gap-2">
      <h3 className="text-label font-medium text-muted">Actions</h3>
      {open ? (
        <ActionForm
          choice={open}
          workspaceId={workspaceId}
          send={(targetId) => open.send(workspaceId, targetId, traceId, runId, expected)}
          note={
            open === DATASET && expected !== null
              ? "The answer you wanted becomes the reference output of the example."
              : null
          }
          onDone={finish}
        />
      ) : (
        <div className="-ml-2.5 flex flex-wrap gap-1">
          <Button
            ref={datasetButton}
            onClick={() => {
              setAdded(null);
              setOpen(DATASET);
            }}
          >
            Add to dataset
          </Button>
          <Button
            ref={queueButton}
            onClick={() => {
              setAdded(null);
              setOpen(QUEUE);
            }}
          >
            Add to review queue
          </Button>
        </div>
      )}
      <output className="text-muted">{added ? `Added to ${added}.` : null}</output>
    </section>
  );
}
