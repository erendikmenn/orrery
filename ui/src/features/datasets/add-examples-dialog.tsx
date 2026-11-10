import { useMutation, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, type RefObject, useEffect, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError, describeError } from "../../api/errors.ts";
import { exactJson } from "../../api/json-text.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { FormFailure } from "../../design/field.tsx";
import { JsonField } from "../../design/json-field.tsx";
import { useDebounced } from "../../design/use-debounced.ts";
import { type ImportPlan, planImport, planSummary } from "./import.ts";
import { LiveNote } from "./live-note.tsx";
import { afterDatasetWrite } from "./queries.ts";

type ExampleCreate = components["schemas"]["ExampleCreate"];

const HINT =
  'One JSON object, a JSON array of them, or one object per line (JSONL). Each needs "inputs", and may have "outputs", "metadata" and "splits".';

type Progress = {
  done: number;
  total: number;
  versions: number[];
  error: unknown;
  /** The user stopped after the batch before `done`. */
  stopped?: boolean;
};

/** The result of a whole import. */
export type AddResult = { examples: number; versions: number[] };

function versionText(versions: number[]): string {
  if (versions.length === 1) {
    return `version ${versions[0]}`;
  }
  return `versions ${versions[0]} to ${versions[versions.length - 1]}`;
}

export function AddExamplesDialog({
  workspaceId,
  datasetId,
  focusAfterClose,
  onClose,
  onAdded,
}: {
  workspaceId: string;
  datasetId: string;
  /** Where focus goes if the opener went away with the empty state. */
  focusAfterClose: RefObject<HTMLElement | null>;
  onClose: () => void;
  onAdded: (result: AddResult) => void;
}) {
  const queryClient = useQueryClient();
  const [text, setText] = useState("");
  const settled = useDebounced(text, 200);
  const preview = useMemo<ImportPlan | null>(
    () => (settled.trim() === "" ? null : planImport(settled)),
    [settled],
  );
  const [formError, setFormError] = useState<string | null>(null);
  const [progress, setProgress] = useState<Progress | null>(null);
  const [plan, setPlan] = useState<ImportPlan | null>(null);
  const [stopping, setStopping] = useState(false);
  const stopRequested = useRef(false);

  // Leaving the page while batches remain stops them, as Stop after this batch does.
  useEffect(
    () => () => {
      stopRequested.current = true;
    },
    [],
  );

  const add = useMutation({
    mutationFn: async ({
      batches,
      from,
      versions,
    }: {
      batches: string[][];
      from: number;
      versions: number[];
    }) => {
      const written = [...versions];
      for (let index = from; index < batches.length; index += 1) {
        // Only between batches: one on its way cannot be called back.
        if (index > from && stopRequested.current) {
          setProgress({
            done: index,
            total: batches.length,
            versions: written,
            error: null,
            stopped: true,
          });
          return { versions: written, stopped: true };
        }
        setProgress({ done: index, total: batches.length, versions: written, error: null });
        const examples = (batches[index] ?? []).map((item) => exactJson<ExampleCreate>(item));
        try {
          const result = await inWorkspace(workspaceId).post("/datasets/{dataset_id}/examples", {
            path: { dataset_id: datasetId },
            body: { examples },
          });
          written.push(result.version);
        } catch (error) {
          setProgress({ done: index, total: batches.length, versions: written, error });
          throw error;
        }
      }
      return { versions: written, stopped: false };
    },
    // Here and not in `mutate`, so a page left mid-way still leaves the list true.
    onSettled: () => afterDatasetWrite(queryClient, workspaceId, datasetId),
  });

  const batchCount = plan?.ok ? plan.batches.length : 0;
  const added = progress?.versions.length ?? 0;
  const failed = progress?.error ? progress : null;
  const unanswered = failed?.error instanceof ApiError && failed.error.status === 0;
  const stopped = progress?.stopped ? progress : null;
  const resumeFrom = stopped ?? (failed !== null && failed.done > 0 ? failed : null);
  const resuming = resumeFrom !== null;
  const batchesRemain = add.isPending && progress !== null && progress.done + 1 < progress.total;

  const start = () => {
    // Once a batch is in, the plan stays: Try again goes on from the batch that failed.
    const next = resuming && plan?.ok ? plan : planImport(text);
    setFormError(next.ok ? null : next.error);
    if (!next.ok) {
      return;
    }
    setPlan(next);
    stopRequested.current = false;
    setStopping(false);
    add.mutate(
      {
        batches: next.batches,
        from: resumeFrom?.done ?? 0,
        versions: resumeFrom?.versions ?? [],
      },
      {
        onSuccess: ({ versions, stopped: stoppedEarly }) => {
          if (!stoppedEarly) {
            onAdded({ examples: next.examples, versions });
          }
        },
      },
    );
  };

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (!add.isPending) {
      start();
    }
  };

  const shownError = formError ?? (preview && !preview.ok ? preview.error : null);
  const canRetry = failed !== null && describeError(failed.error).canRetry;

  return (
    <Dialog
      title="Add examples"
      onClose={onClose}
      focusAfterClose={focusAfterClose}
      busy={add.isPending}
    >
      <form aria-label="Add examples" onSubmit={submit} className="flex flex-col gap-3" noValidate>
        <JsonField
          label="Examples"
          name="examples"
          rows={12}
          hint={HINT}
          value={text}
          onChange={(event) => {
            setText(event.target.value);
            setFormError(null);
          }}
          readOnly={resuming}
          error={shownError}
        />
        <div>
          <p className="text-muted">
            Each batch of up to 1,000 examples and under 1 MiB makes one new version.
          </p>
          <LiveNote className="pt-3">
            {preview?.ok ? planSummary(preview.examples, preview.batches.length) : null}
          </LiveNote>
          <LiveNote className="pt-3 text-muted">
            {add.isPending && batchCount > 1
              ? `Adding batch ${(progress?.done ?? 0) + 1} of ${batchCount} ...`
              : null}
          </LiveNote>
          <LiveNote className="pt-3">
            {stopped
              ? `Stopped. ${added} of ${stopped.total} batches were added (${versionText(stopped.versions)}). Add the rest goes on from there.`
              : null}
          </LiveNote>
        </div>
        {failed ? (
          <div className="flex flex-col gap-1">
            <div role="alert" className="flex flex-col gap-1">
              {resuming ? (
                <p className="font-medium text-accent">
                  {`${added} of ${failed.total} batches were added (${versionText(failed.versions)}). The next batch failed, and Try again goes on from there.`}
                </p>
              ) : unanswered ? null : (
                <p className="font-medium text-accent">Nothing was added.</p>
              )}
              {unanswered ? (
                <p className="text-muted">
                  The server did not answer, so this batch may have been added: check the versions
                  first.
                </p>
              ) : null}
            </div>
            <FormFailure error={failed.error} />
          </div>
        ) : null}
        <div className="flex flex-wrap justify-end gap-2">
          {batchesRemain ? (
            <Button
              aria-disabled={stopping}
              onClick={() => {
                stopRequested.current = true;
                setStopping(true);
              }}
            >
              {stopping ? "Stopping ..." : "Stop after this batch"}
            </Button>
          ) : (
            <Button aria-disabled={add.isPending} onClick={() => !add.isPending && onClose()}>
              {resuming ? "Stop here" : "Cancel"}
            </Button>
          )}
          <Button strong type="submit" aria-disabled={add.isPending}>
            {add.isPending
              ? "Adding ..."
              : stopped
                ? "Add the rest"
                : failed && canRetry
                  ? "Try again"
                  : "Add examples"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}
