import { useMutation, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { FormFailure, SelectField, TextField, fieldError } from "../../design/field.tsx";
import { MonoValue } from "../../design/values.tsx";
import { useRefusalFocus } from "./use-refusal-focus.ts";

export type FeedbackKey = components["schemas"]["FeedbackConfig"];
type ConfigBody = components["schemas"]["FeedbackConfigBody"];
type ConfigKind = ConfigBody["type"];

type PointRow = { rowId: number; value: string; label: string };

const KINDS: ConfigKind[] = ["continuous", "categorical", "freeform"];

export const feedbackKeysKey = (workspaceId: string) =>
  workspaceKey(workspaceId, "feedback-configs");

const FIELDS = [
  "feedback_key",
  "config.type",
  "config.min",
  "config.max",
  "config.categories",
  "is_lower_score_better",
];

const asText = (value: number | null | undefined) =>
  value === null || value === undefined ? "" : String(value);

const optionalNumber = (text: string): number | undefined =>
  text.trim() === "" ? undefined : Number(text);

const toRows = (categories: ConfigBody["categories"]): PointRow[] =>
  (categories ?? []).map((category, index) => ({
    rowId: index,
    value: String(category.value),
    label: category.label ?? "",
  }));

type ReadRows =
  { categories: NonNullable<ConfigBody["categories"]>; problem: null } | { problem: string };

/** The rows as categories. A row left blank is no category. */
function readRows(rows: PointRow[]): ReadRows {
  const categories: NonNullable<ConfigBody["categories"]> = [];
  for (const row of rows) {
    const value = row.value.trim();
    const label = row.label.trim();
    if (value === "" && label === "") {
      continue;
    }
    if (value === "" || !Number.isFinite(Number(value))) {
      return { problem: "Give every row a number, or remove the row." };
    }
    categories.push(label === "" ? { value: Number(value) } : { value: Number(value), label });
  }
  return { categories, problem: null };
}

type DialogProps = {
  workspaceId: string;
  /** Null for a new key. */
  existing: FeedbackKey | null;
  /** The keys that already have a config: a new one must not replace one of them silently. */
  knownKeys: ReadonlySet<string>;
  onClose: () => void;
  onSaved: (key: string, created: boolean) => void;
};

type SaveRequest = { key: string; config: ConfigBody; lower: boolean };

/** A key's config. A save replaces the whole config. docs/ui.md section 7.8. */
export function FeedbackKeyDialog({
  workspaceId,
  existing,
  knownKeys,
  onClose,
  onSaved,
}: DialogProps) {
  const queryClient = useQueryClient();
  const [key, setKey] = useState("");
  const [kind, setKind] = useState<ConfigKind>(existing?.config.type ?? "continuous");
  const [min, setMin] = useState(asText(existing?.config.min));
  const [max, setMax] = useState(asText(existing?.config.max));
  const [lower, setLower] = useState(existing?.is_lower_score_better ?? false);
  const [rows, setRows] = useState<PointRow[]>(() => toRows(existing?.config.categories));
  const [problem, setProblem] = useState<string | null>(null);
  const [keyProblem, setKeyProblem] = useState<string | null>(null);
  const [refusals, setRefusals] = useState(0);
  const nextRowId = useRef(rows.length);
  const addRowButton = useRef<HTMLButtonElement>(null);
  const saveButton = useRef<HTMLButtonElement>(null);
  const formElement = useRef<HTMLFormElement>(null);

  const save = useMutation({
    mutationFn: (request: SaveRequest) =>
      inWorkspace(workspaceId).put("/feedback-configs/{feedback_key}", {
        path: { feedback_key: request.key },
        body: { config: request.config, is_lower_score_better: request.lower },
      }),
    onSuccess: (_, request) => {
      void queryClient.invalidateQueries({ queryKey: feedbackKeysKey(workspaceId) });
      onSaved(request.key, existing === null);
    },
    onError: (error) => {
      if (error instanceof ApiError && error.status === 409) {
        void queryClient.invalidateQueries({ queryKey: feedbackKeysKey(workspaceId) });
      }
    },
  });

  useRefusalFocus(formElement, save.error, refusals);

  const refuse = (rowsProblem: string | null, keyError: string | null) => {
    setProblem(rowsProblem);
    setKeyProblem(keyError);
    setRefusals((count) => count + 1);
  };

  const updateRow = (rowId: number, change: Partial<PointRow>) =>
    setRows((current) => current.map((row) => (row.rowId === rowId ? { ...row, ...change } : row)));

  const buildConfig = (): ConfigBody | string => {
    if (kind === "freeform") {
      return { type: "freeform" };
    }
    const read = readRows(rows);
    if (read.problem !== null) {
      return read.problem;
    }
    if (kind === "categorical") {
      return read.categories.length < 2
        ? "A categorical key needs at least two categories."
        : { type: "categorical", categories: read.categories };
    }
    const bounds: ConfigBody = {
      type: "continuous",
      min: optionalNumber(min),
      max: optionalNumber(max),
    };
    return read.categories.length > 0 ? { ...bounds, categories: read.categories } : bounds;
  };

  const submit = () => {
    if (save.isPending) {
      return;
    }
    const finalKey = existing?.feedback_key ?? key.trim();
    const config = buildConfig();
    const keyError =
      existing !== null
        ? null
        : finalKey === ""
          ? "Enter a key."
          : knownKeys.has(finalKey)
            ? `The key ${finalKey} already has a config. Edit it in the list.`
            : null;
    if (typeof config === "string" || keyError !== null) {
      refuse(typeof config === "string" ? config : null, keyError);
      return;
    }
    setProblem(null);
    setKeyProblem(null);
    save.mutate({ key: finalKey, config, lower });
  };

  const handle = (event: FormEvent) => {
    event.preventDefault();
    submit();
  };

  const showsRows = kind !== "freeform";
  const rowError = problem ?? fieldError(save.error, "config.categories");
  return (
    <Dialog
      title={existing === null ? "New feedback key" : `Edit ${existing.feedback_key}`}
      onClose={onClose}
      busy={save.isPending}
    >
      <form ref={formElement} onSubmit={handle} className="flex flex-col gap-3">
        <p className="text-muted">
          New feedback on this key must fit this config. Feedback stored before keeps its values.
        </p>
        {existing === null ? (
          <TextField
            label="Key"
            required
            mono
            autoComplete="off"
            spellCheck={false}
            maxLength={256}
            value={key}
            onChange={(event) => setKey(event.target.value)}
            error={keyProblem ?? fieldError(save.error, "feedback_key")}
          />
        ) : (
          <p className="text-muted">
            Key <MonoValue>{existing.feedback_key}</MonoValue>
          </p>
        )}
        <SelectField
          label="Type"
          value={kind}
          onChange={(event) => setKind(event.target.value as ConfigKind)}
          error={fieldError(save.error, "config.type")}
        >
          {KINDS.map((option) => (
            <option key={option} value={option}>
              {option}
            </option>
          ))}
        </SelectField>
        {kind === "continuous" ? (
          <div className="flex flex-wrap gap-3">
            <TextField
              label="Lowest score (optional)"
              mono
              type="number"
              step="any"
              value={min}
              onChange={(event) => setMin(event.target.value)}
              error={fieldError(save.error, "config.min")}
              className="min-w-0 flex-[1_1_140px]"
            />
            <TextField
              label="Highest score (optional)"
              mono
              type="number"
              step="any"
              value={max}
              onChange={(event) => setMax(event.target.value)}
              error={fieldError(save.error, "config.max")}
              className="min-w-0 flex-[1_1_140px]"
            />
          </div>
        ) : null}
        {showsRows ? (
          <fieldset className="flex flex-col gap-2">
            <legend className="mb-1 text-label text-muted">
              {kind === "categorical" ? "Categories (at least two)" : "Labelled points (optional)"}
            </legend>
            {rows.map((row, index) => (
              <div key={row.rowId} className="flex flex-wrap items-end gap-2">
                <TextField
                  label={`Row ${index + 1} value`}
                  mono
                  type="number"
                  step="any"
                  value={row.value}
                  onChange={(event) => updateRow(row.rowId, { value: event.target.value })}
                  className="min-w-0 flex-[1_1_100px]"
                />
                <TextField
                  label={`Row ${index + 1} label (optional)`}
                  autoComplete="off"
                  maxLength={256}
                  value={row.label}
                  onChange={(event) => updateRow(row.rowId, { label: event.target.value })}
                  className="min-w-0 flex-[2_1_140px]"
                />
                <Button
                  aria-label={`Remove row ${index + 1}`}
                  onClick={() => {
                    setRows((current) => current.filter((other) => other.rowId !== row.rowId));
                    addRowButton.current?.focus();
                  }}
                >
                  Remove
                </Button>
              </div>
            ))}
            <div>
              <Button
                ref={addRowButton}
                onClick={() => {
                  setRows((current) => [
                    ...current,
                    { rowId: nextRowId.current, value: "", label: "" },
                  ]);
                  nextRowId.current += 1;
                }}
              >
                Add row
              </Button>
            </div>
            {rowError ? (
              <p role="alert" className="font-medium text-accent">
                {rowError}
              </p>
            ) : null}
          </fieldset>
        ) : null}
        <div className="flex flex-col gap-1">
          <div>
            <button
              type="button"
              aria-pressed={lower}
              onClick={() => setLower((current) => !current)}
              className="min-h-11 rounded-md px-2.5 font-medium text-muted hover:bg-hover hover:text-ink aria-pressed:bg-sel aria-pressed:text-ink aria-pressed:underline"
            >
              Lower score is better
            </button>
          </div>
        </div>
        <FormFailure
          error={save.error}
          fields={FIELDS}
          onRetry={submit}
          focusOnRetry={saveButton}
        />
        <div className="flex flex-wrap justify-end gap-2">
          <Button aria-disabled={save.isPending} onClick={() => !save.isPending && onClose()}>
            Cancel
          </Button>
          <Button ref={saveButton} type="submit" strong aria-disabled={save.isPending}>
            {save.isPending ? "Saving ..." : "Save key"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}
