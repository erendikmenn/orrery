import { type FormEvent, useId, useState } from "react";

import { Button } from "./button.tsx";

export type RangePreset = "1h" | "24h" | "7d" | "30d";
export type RangeChoice = RangePreset | "custom";

export type TimeRangeValue = { range: RangeChoice; from?: string; to?: string };

export const DEFAULT_RANGE: RangePreset = "24h";

export const RANGE_MS: Record<RangePreset, number> = {
  "1h": 3_600_000,
  "24h": 86_400_000,
  "7d": 604_800_000,
  "30d": 2_592_000_000,
};

const LABELS: Record<RangeChoice, string> = {
  "1h": "1 h",
  "24h": "24 h",
  "7d": "7 d",
  "30d": "30 d",
  custom: "Custom",
};

const CHOICES = Object.keys(LABELS) as RangeChoice[];

export const isRangeChoice = (value: unknown): value is RangeChoice =>
  CHOICES.some((choice) => choice === value);

export type TimeWindow = { from: string; to: string };

/** The window a range stands for. A custom range without both ends reads as the default. */
export function windowOf(value: TimeRangeValue, now: number): TimeWindow {
  if (value.range === "custom" && value.from && value.to) {
    return { from: value.from, to: value.to };
  }
  const span = RANGE_MS[value.range === "custom" ? DEFAULT_RANGE : value.range];
  return { from: new Date(now - span).toISOString(), to: new Date(now).toISOString() };
}

/** What a datetime-local input shows for a timestamp, in the browser's time zone. */
function toLocalInput(timestamp: string): string {
  const date = new Date(timestamp);
  if (Number.isNaN(date.getTime())) {
    return "";
  }
  return new Date(date.getTime() - date.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

/** A select or input in a screen's toolbar: a control beside the range. */
export const TOOLBAR_FIELD = "h-11 rounded-md border border-muted bg-panel px-2 text-body text-ink";

function CustomRange({
  value,
  showing,
  onChange,
}: {
  value: TimeRangeValue;
  showing: TimeWindow | undefined;
  onChange: (value: TimeRangeValue) => void;
}) {
  const [refused, setRefused] = useState(false);
  // The fields' default values are only read when they open.
  const [shown] = useState(() => showing ?? windowOf(value, Date.now()));
  const refusalId = useId();
  const invalid = refused
    ? ({ "aria-invalid": true, "aria-describedby": refusalId } as const)
    : undefined;

  const apply = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const form = new FormData(event.currentTarget);
    const from = new Date(String(form.get("from")));
    const to = new Date(String(form.get("to")));
    const valid = from.getTime() < to.getTime();
    setRefused(!valid);
    if (valid) {
      onChange({ range: "custom", from: from.toISOString(), to: to.toISOString() });
    }
  };

  return (
    <form onSubmit={apply} className="flex flex-wrap items-end gap-2">
      <label className="flex flex-col gap-1 text-label text-muted">
        From
        <input
          type="datetime-local"
          name="from"
          required
          defaultValue={toLocalInput(shown.from)}
          className={TOOLBAR_FIELD}
          {...invalid}
        />
      </label>
      <label className="flex flex-col gap-1 text-label text-muted">
        To
        <input
          type="datetime-local"
          name="to"
          required
          defaultValue={toLocalInput(shown.to)}
          className={TOOLBAR_FIELD}
          {...invalid}
        />
      </label>
      <Button strong type="submit">
        Apply range
      </Button>
      {refused ? (
        <p id={refusalId} role="alert" className="font-medium text-accent">
          From must be before To.
        </p>
      ) : null}
    </form>
  );
}

/** The range control every time-bound read shares. docs/ui.md section 4.5. */
export function TimeRange({
  value,
  showing,
  onChange,
}: {
  value: TimeRangeValue;
  /** The window the list has actually read, once it has answered: Custom opens on it. */
  showing?: TimeWindow;
  onChange: (value: TimeRangeValue) => void;
}) {
  // Custom shows before it applies, so it is local, but only for the range it was picked
  // on: when the URL moves to another one, that wins.
  const [pickedOn, setPickedOn] = useState<RangeChoice | null>(null);
  // Applied, the URL holds Custom: a later return to that preset is the preset.
  if (value.range === "custom" && pickedOn !== null) {
    setPickedOn(null);
  }
  const custom = value.range === "custom" || pickedOn === value.range;

  return (
    <>
      <label className="flex items-center gap-2 text-muted">
        Range
        <select
          value={custom ? "custom" : value.range}
          onChange={(event) => {
            const range = event.target.value as RangeChoice;
            setPickedOn(range === "custom" ? value.range : null);
            if (range !== "custom") {
              onChange({ range });
            }
          }}
          className={TOOLBAR_FIELD}
        >
          {CHOICES.map((choice) => (
            <option key={choice} value={choice}>
              {LABELS[choice]}
            </option>
          ))}
        </select>
      </label>
      {custom ? <CustomRange value={value} showing={showing} onChange={onChange} /> : null}
    </>
  );
}
