import { useMemo, useState } from "react";

import { prettyJson } from "../api/json-text.ts";
import { Button } from "./button.tsx";

const SHOWN_CHARS = 64 * 1024;

function pretty(text: string): string {
  try {
    return prettyJson(text);
  } catch {
    // What the API stored is shown as it is: the text is the fact.
    return text;
  }
}

/** A JSON value as text, read-only, with its numbers as stored. Never interpreted. */
export function JsonBlock({ label, text }: { label: string; text: string }) {
  const shown = useMemo(() => pretty(text), [text]);
  const [all, setAll] = useState(false);
  const cut = !all && shown.length > SHOWN_CHARS;
  return (
    <section aria-label={label} className="flex min-w-0 flex-col gap-1">
      <h3 className="text-label font-medium text-muted">{label}</h3>
      <pre className="rounded-md bg-panel p-3 font-mono text-label leading-[1.55] wrap-anywhere whitespace-pre-wrap text-ink">
        {cut ? shown.slice(0, SHOWN_CHARS) : shown}
      </pre>
      {cut ? (
        <div>
          <Button onClick={() => setAll(true)} className="-ml-2.5">
            Show all {shown.length.toLocaleString("en-US")} characters
          </Button>
        </div>
      ) : null}
    </section>
  );
}
