// A group here is a named place, and a fieldset would be a part of a form.
// oxlint-disable jsx-a11y/prefer-tag-over-role
import { type ReactNode, useMemo, useState } from "react";

import type { JsonNode } from "../../api/json-lossless.ts";
import { type Message, readable } from "./readable.ts";

/** Long text scrolls inside its block, so the panel stays short enough to look through. */
const TEXT =
  "max-h-96 overflow-auto leading-[1.5] wrap-anywhere whitespace-pre-wrap focus-visible:rounded-sm";

function Said({ label, children }: { label: string; children: string }) {
  return (
    // A labelled tab stop: the keyboard scrolls long text only through this.
    <div
      role="group"
      aria-label={label}
      // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex
      tabIndex={0}
      className={TEXT}
    >
      {children}
    </div>
  );
}

function MessageBlock({ message, label }: { message: Message; label: string }) {
  const fromModel = message.role === "assistant";
  return (
    <li className={`rounded-md px-3 py-2 ${fromModel ? "bg-wash" : "bg-bg"}`}>
      <span className={`text-label font-medium ${fromModel ? "text-mark" : "text-muted"}`}>
        {message.role}
      </span>
      {message.text === "" ? null : <Said label={`${label}, ${message.role}`}>{message.text}</Said>}
      {message.toolCalls.map((call, index) => (
        // The same call can be made twice in one message, so only its place names it.
        // oxlint-disable-next-line react/no-array-index-key
        <p key={index} className="font-mono text-label wrap-anywhere">
          <span className="text-muted">calls </span>
          {call.name}({call.args})
        </p>
      ))}
      {message.text === "" && message.toolCalls.length === 0 ? (
        <p className="text-muted">This message is empty.</p>
      ) : null}
    </li>
  );
}

/** A payload as a reader wants it, with its JSON one press away. docs/ui.md section 7.4. */
export function ReadableView({
  value,
  label,
  json,
}: {
  value: JsonNode;
  label: string;
  json: ReactNode;
}) {
  const read = useMemo(() => readable(value), [value]);
  const [asJson, setAsJson] = useState(false);
  if (read.kind === "none") {
    return json;
  }
  return (
    <div className="flex flex-col">
      <button
        type="button"
        aria-pressed={asJson}
        aria-label={`${label} as JSON`}
        onClick={() => setAsJson(!asJson)}
        className="-mt-9 -mr-2.5 min-h-11 self-end rounded-md px-2.5 text-label font-medium text-muted hover:text-ink aria-pressed:text-mark aria-pressed:underline"
      >
        JSON
      </button>
      {asJson ? (
        json
      ) : read.kind === "text" ? (
        <div className="rounded-md bg-bg px-3 py-2">
          {read.text === "" ? (
            <p className="text-muted">This text is empty.</p>
          ) : (
            <Said label={label}>{read.text}</Said>
          )}
        </div>
      ) : (
        <ol className="flex flex-col gap-1.5">
          {read.messages.map((message, index) => (
            // Messages have no id, and a stored payload does not change.
            // oxlint-disable-next-line react/no-array-index-key
            <MessageBlock key={index} message={message} label={label} />
          ))}
        </ol>
      )}
    </div>
  );
}
