import { useMutation } from "@tanstack/react-query";
import { type FormEvent, useId, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { useRefusalFocus } from "./use-refusal-focus.ts";

type PriceCreate = components["schemas"]["ModelPriceCreate"];
type PriceDetails = components["schemas"]["PriceDetails"];
type DetailRow = { rowId: number; name: string; price: string };

const FIELDS = [
  "provider",
  "model_pattern",
  "input_usd_per_million",
  "output_usd_per_million",
  "input_price_details",
  "output_price_details",
  "valid_from",
  "priority",
];

const MAX_PRICE = 1_000_000;
const PRICE_INPUT = { type: "number", min: 0, max: MAX_PRICE, step: "any" } as const;

function optionalText(text: string): string | undefined {
  const trimmed = text.trim();
  return trimmed === "" ? undefined : trimmed;
}

/** A price typed in the form. Null when it cannot be one, so the server is not asked. */
function priceOf(text: string): number | null {
  const trimmed = text.trim();
  const value = Number(trimmed);
  return trimmed === "" || !Number.isFinite(value) ? null : value;
}

type ReadDetails = { details: PriceDetails; problem: null } | { problem: string };

function readDetails(rows: DetailRow[]): ReadDetails {
  const details: PriceDetails = {};
  for (const row of rows) {
    const name = row.name.trim();
    if (name === "" && row.price.trim() === "") {
      continue;
    }
    const price = priceOf(row.price);
    if (name === "" || price === null) {
      return { problem: "Give every token type a name and a price, or remove the row." };
    }
    if (Object.hasOwn(details, name)) {
      return { problem: `Two rows name ${name}. Keep one.` };
    }
    details[name] = price;
  }
  return { details, problem: null };
}

function DetailRows({
  legend,
  rows,
  onChange,
  error,
}: {
  legend: string;
  rows: DetailRow[];
  onChange: (rows: DetailRow[]) => void;
  error: string | null;
}) {
  const nextRowId = useRef(0);
  const addButton = useRef<HTMLButtonElement>(null);
  const update = (rowId: number, change: Partial<DetailRow>) =>
    onChange(rows.map((row) => (row.rowId === rowId ? { ...row, ...change } : row)));
  return (
    <fieldset className="flex flex-col gap-2">
      <legend className="mb-1 text-label text-muted">{legend}</legend>
      {rows.map((row, index) => (
        <div key={row.rowId} className="flex flex-wrap items-end gap-2">
          <TextField
            label={`${legend}: row ${index + 1} token type`}
            mono
            autoComplete="off"
            spellCheck={false}
            maxLength={64}
            value={row.name}
            onChange={(event) => update(row.rowId, { name: event.target.value })}
            className="min-w-0 flex-[2_1_130px]"
          />
          <TextField
            label={`${legend}: row ${index + 1} USD per million`}
            mono
            {...PRICE_INPUT}
            value={row.price}
            onChange={(event) => update(row.rowId, { price: event.target.value })}
            className="min-w-0 flex-[1_1_110px]"
          />
          <Button
            aria-label={`Remove ${legend} row ${index + 1}`}
            onClick={() => {
              onChange(rows.filter((other) => other.rowId !== row.rowId));
              addButton.current?.focus();
            }}
          >
            Remove
          </Button>
        </div>
      ))}
      <div>
        <Button
          ref={addButton}
          onClick={() => {
            onChange([...rows, { rowId: nextRowId.current, name: "", price: "" }]);
            nextRowId.current += 1;
          }}
        >
          Add token type
        </Button>
      </div>
      {error ? (
        <p role="alert" className="font-medium text-accent">
          {error}
        </p>
      ) : null}
    </fieldset>
  );
}

/** A 409 here means the workspace has its 500 rows. docs/ui.md section 7.8. */
function createFailure(error: unknown): unknown {
  if (error instanceof ApiError && error.status === 409) {
    return new ApiError(
      409,
      error.code,
      `This workspace already has its 500 price rows, and rows are never removed. (${error.message})`,
      error.requestId,
      error.details,
    );
  }
  return error;
}

type DialogProps = {
  workspaceId: string;
  onClose: () => void;
  onCreated: (pattern: string) => void;
  /** The server refused with a 409: what it knows differs, so the list reads itself again. */
  onConflict: () => void;
};

/** Adds a row of the workspace's prices. docs/ui.md section 7.8. */
export function PriceDialog({ workspaceId, onClose, onCreated, onConflict }: DialogProps) {
  const [pattern, setPattern] = useState("");
  const [provider, setProvider] = useState("");
  const [input, setInput] = useState("");
  const [output, setOutput] = useState("");
  const [inputRows, setInputRows] = useState<DetailRow[]>([]);
  const [outputRows, setOutputRows] = useState<DetailRow[]>([]);
  const [validFrom, setValidFrom] = useState("");
  const [priority, setPriority] = useState("");
  const [problems, setProblems] = useState<Record<string, string>>({});
  const [refusals, setRefusals] = useState(0);
  const saveButton = useRef<HTMLButtonElement>(null);
  const formElement = useRef<HTMLFormElement>(null);
  const warningId = useId();

  const save = useMutation({
    mutationFn: (body: PriceCreate) => inWorkspace(workspaceId).post("/model-prices", { body }),
    onSuccess: (price) => onCreated(price.model_pattern),
    onError: (error) => {
      if (error instanceof ApiError && error.status === 409) {
        onConflict();
      }
    },
  });

  useRefusalFocus(formElement, save.error, refusals);

  const submit = () => {
    if (save.isPending) {
      return;
    }
    const inputDetails = readDetails(inputRows);
    const outputDetails = readDetails(outputRows);
    const inputPrice = priceOf(input);
    const outputPrice = priceOf(output);
    const found: Record<string, string> = {};
    if (pattern.trim() === "") {
      found.model_pattern = "Enter the model pattern.";
    }
    if (inputPrice === null) {
      found.input_usd_per_million = "Enter a price for input tokens.";
    }
    if (outputPrice === null) {
      found.output_usd_per_million = "Enter a price for output tokens.";
    }
    if (inputDetails.problem !== null) {
      found.input_price_details = inputDetails.problem;
    }
    if (outputDetails.problem !== null) {
      found.output_price_details = outputDetails.problem;
    }
    setProblems(found);
    if (
      Object.keys(found).length > 0 ||
      inputPrice === null ||
      outputPrice === null ||
      inputDetails.problem !== null ||
      outputDetails.problem !== null
    ) {
      setRefusals((count) => count + 1);
      return;
    }
    save.mutate({
      provider: optionalText(provider),
      model_pattern: pattern.trim(),
      input_usd_per_million: inputPrice,
      output_usd_per_million: outputPrice,
      input_price_details:
        Object.keys(inputDetails.details).length > 0 ? inputDetails.details : undefined,
      output_price_details:
        Object.keys(outputDetails.details).length > 0 ? outputDetails.details : undefined,
      // A date input means the start of that day in UTC, and the contract wants a timestamp.
      valid_from: validFrom === "" ? undefined : `${validFrom}T00:00:00.000000Z`,
      // The contract's default, sent because the generated type requires it.
      priority: priority.trim() === "" ? 0 : Number(priority),
    });
  };

  const handle = (event: FormEvent) => {
    event.preventDefault();
    submit();
  };

  const errorOf = (field: string) => problems[field] ?? fieldError(save.error, field);

  return (
    <Dialog title="New model price" onClose={onClose} busy={save.isPending} describedBy={warningId}>
      <form ref={formElement} onSubmit={handle} className="flex flex-col gap-3">
        <p id={warningId} className="font-medium">
          A row is never changed or removed. It applies only to events received from now on: costs
          already stored stay as they are.
        </p>
        <TextField
          label="Model pattern"
          required
          mono
          autoComplete="off"
          spellCheck={false}
          maxLength={512}
          value={pattern}
          onChange={(event) => setPattern(event.target.value)}
          error={errorOf("model_pattern")}
          hint="A regular expression searched in the run's model name. Anchor it with ^ and $ to match whole names."
        />
        <TextField
          label="Provider (optional, empty means every provider)"
          mono
          autoComplete="off"
          spellCheck={false}
          maxLength={128}
          value={provider}
          onChange={(event) => setProvider(event.target.value)}
          error={errorOf("provider")}
        />
        <div className="flex flex-wrap gap-3">
          <TextField
            label="Input, USD per million tokens"
            required
            mono
            {...PRICE_INPUT}
            value={input}
            onChange={(event) => setInput(event.target.value)}
            error={errorOf("input_usd_per_million")}
            className="min-w-0 flex-[1_1_180px]"
          />
          <TextField
            label="Output, USD per million tokens"
            required
            mono
            {...PRICE_INPUT}
            value={output}
            onChange={(event) => setOutput(event.target.value)}
            error={errorOf("output_usd_per_million")}
            className="min-w-0 flex-[1_1_180px]"
          />
        </div>
        <DetailRows
          legend="Input token types (optional)"
          rows={inputRows}
          onChange={setInputRows}
          error={errorOf("input_price_details")}
        />
        <DetailRows
          legend="Output token types (optional)"
          rows={outputRows}
          onChange={setOutputRows}
          error={errorOf("output_price_details")}
        />
        <div className="flex flex-wrap gap-3">
          <TextField
            label="Valid from, runs started that day UTC or later (optional)"
            mono
            type="date"
            value={validFrom}
            onChange={(event) => setValidFrom(event.target.value)}
            error={errorOf("valid_from")}
            className="min-w-0 flex-[1_1_180px]"
          />
          <TextField
            label="Priority (optional, highest wins)"
            mono
            type="number"
            step={1}
            min={-1_000_000}
            max={1_000_000}
            inputMode="numeric"
            value={priority}
            onChange={(event) => setPriority(event.target.value)}
            error={errorOf("priority")}
            className="min-w-0 flex-[1_1_180px]"
          />
        </div>
        <FormFailure
          error={createFailure(save.error)}
          fields={FIELDS}
          onRetry={submit}
          focusOnRetry={saveButton}
        />
        <div className="flex flex-wrap justify-end gap-2">
          <Button aria-disabled={save.isPending} onClick={() => !save.isPending && onClose()}>
            Cancel
          </Button>
          <Button ref={saveButton} type="submit" strong aria-disabled={save.isPending}>
            {save.isPending ? "Adding ..." : "Add price"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}
