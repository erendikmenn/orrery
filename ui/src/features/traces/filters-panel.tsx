import { type FormEvent, type ReactNode, useEffect, useRef } from "react";

import { Button } from "../../design/button.tsx";
import { type FilterFields, parseFilterFields } from "./search.ts";

const FIELD = "h-11 w-full rounded-md border border-muted bg-panel px-3 text-body text-ink";

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="flex flex-col gap-1 text-label text-muted">
      {label}
      {children}
    </label>
  );
}

function TextField({ label, name, value }: { label: string; name: string; value?: string }) {
  return (
    <Field label={label}>
      <input name={name} defaultValue={value} className={FIELD} />
    </Field>
  );
}

function NumberField({
  label,
  name,
  value,
  min = "0",
}: {
  label: string;
  name: string;
  value?: number;
  /** Latency, tokens and cost cannot be negative. A feedback score can. */
  min?: string;
}) {
  return (
    <Field label={label}>
      <input
        type="number"
        name={name}
        min={min || undefined}
        step="any"
        defaultValue={value}
        className={`${FIELD} font-mono`}
      />
    </Field>
  );
}

type FiltersPanelProps = {
  fields: FilterFields;
  /** Why the server refused the filter, if it did. */
  refusal: string | null;
  onApply: (fields: FilterFields) => void;
  onClear: () => void;
};

/**
 * The fields, for a form of its own to read with FormData: named after `FilterFields`.
 * Tags and metadata keys are free text: the API cannot list them (gap L3 of docs/ui.md).
 */
export function FilterControls({ fields }: { fields: FilterFields }) {
  return (
    <div className="grid grid-cols-[repeat(auto-fill,minmax(150px,1fr))] gap-3">
      <TextField label="Run type" name="run_type" value={fields.run_type} />
      <Field label="Status">
        <select name="status" defaultValue={fields.status ?? ""} className={FIELD}>
          <option value="">Any</option>
          <option value="success">ok</option>
          <option value="pending">running</option>
          <option value="error">error</option>
          <option value="zombie">zombie</option>
        </select>
      </Field>
      <NumberField label="Latency at least (s)" name="latency_min" value={fields.latency_min} />
      <NumberField label="Latency at most (s)" name="latency_max" value={fields.latency_max} />
      <NumberField label="Tokens at least" name="tokens_min" value={fields.tokens_min} />
      <NumberField label="Tokens at most" name="tokens_max" value={fields.tokens_max} />
      <NumberField label="Cost at least ($)" name="cost_min" value={fields.cost_min} />
      <NumberField label="Cost at most ($)" name="cost_max" value={fields.cost_max} />
      <TextField label="Tag" name="tag" value={fields.tag} />
      <TextField label="Metadata key" name="metadata_key" value={fields.metadata_key} />
      <TextField label="Metadata value" name="metadata_value" value={fields.metadata_value} />
      <TextField label="Feedback key" name="feedback_key" value={fields.feedback_key} />
      <NumberField
        label="Feedback score at least"
        name="feedback_min"
        value={fields.feedback_min}
        min=""
      />
    </div>
  );
}

/** The fields are read from the form when it is applied, so typing starts no query. */
export function FiltersPanel({ fields, refusal, onApply, onClear }: FiltersPanelProps) {
  const form = useRef<HTMLFormElement>(null);
  const applied = JSON.stringify(fields);

  // The URL can change from elsewhere. The values change in place: remounting the form
  // would drop the keyboard focus on every Apply.
  useEffect(() => {
    const values = JSON.parse(applied) as Record<string, unknown>;
    for (const control of form.current?.elements ?? []) {
      if (control instanceof HTMLInputElement || control instanceof HTMLSelectElement) {
        control.value = String(values[control.name] ?? "");
      }
    }
  }, [applied]);

  const apply = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    onApply(parseFilterFields(Object.fromEntries(new FormData(event.currentTarget))));
  };

  return (
    <form
      ref={form}
      aria-label="Filters"
      onSubmit={apply}
      className="mx-5 mt-3 flex flex-col gap-3 rounded-md bg-panel p-3"
    >
      {refusal ? (
        <p role="alert" className="font-medium text-accent">
          {refusal}
        </p>
      ) : null}
      <FilterControls fields={fields} />
      <div className="flex flex-wrap gap-2">
        <Button strong type="submit">
          Apply filters
        </Button>
        <Button onClick={onClear}>Clear filters</Button>
      </div>
    </form>
  );
}
