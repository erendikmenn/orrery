import { type ReactNode, useRef } from "react";

import { Button } from "../../design/button.tsx";
import { FIELD_CONTROL, fieldError } from "../../design/field.tsx";
import { JsonField } from "../../design/json-field.tsx";
import { type MessageDraft, newMessage } from "./draft.ts";

/**
 * The messages of a prompt, each with its role: the judge of an evaluator and the chat
 * target of an experiment share them. `children` says what a variable may start with.
 */
export function MessagesField({
  messages,
  fieldPrefix,
  sentRows,
  error,
  onChange,
  children,
  headingLevel = 2,
}: {
  messages: MessageDraft[];
  /** Where the server names these messages: `config.messages` or `target.messages`. */
  fieldPrefix: string;
  /** The messages of the last save, in order: a refusal names a message by its place then. */
  sentRows: readonly number[];
  error: unknown;
  onChange: (messages: MessageDraft[]) => void;
  children: ReactNode;
  /** 3 when the messages sit under a section of their own, as a chat target. */
  headingLevel?: 2 | 3;
}) {
  const Heading = `h${headingLevel}` as const;
  const setMessage = (rowId: number, change: Partial<MessageDraft>) =>
    onChange(messages.map((row) => (row.rowId === rowId ? { ...row, ...change } : row)));

  const addMessage = useRef<HTMLButtonElement>(null);

  return (
    <section aria-label="Messages" className="flex flex-col gap-3">
      <Heading className="text-label font-medium text-muted">Messages</Heading>
      <p className="text-muted">{children}</p>
      {messages.map((row, index) => (
        <div key={row.rowId} className="flex flex-col gap-2">
          <div className="flex flex-wrap items-end gap-2">
            <label className="flex flex-col gap-1 text-label text-muted">
              Role of message {index + 1}
              <select
                value={row.role}
                onChange={(event) =>
                  setMessage(row.rowId, { role: event.target.value as MessageDraft["role"] })
                }
                className={FIELD_CONTROL}
              >
                <option value="system">system</option>
                <option value="user">user</option>
                <option value="assistant">assistant</option>
              </select>
            </label>
            {messages.length > 1 ? (
              <Button
                onClick={() => {
                  // This button goes away with its row: section 2.6 of docs/ui.md.
                  addMessage.current?.focus();
                  onChange(messages.filter((other) => other.rowId !== row.rowId));
                }}
              >
                Remove message {index + 1}
              </Button>
            ) : null}
          </div>
          <JsonField
            label={`Content of message ${index + 1}`}
            value={row.content}
            rows={4}
            aria-required={row.role === "user"}
            error={fieldError(error, `${fieldPrefix}[${sentRows.indexOf(row.rowId)}].content`)}
            onChange={(event) => setMessage(row.rowId, { content: event.target.value })}
          />
        </div>
      ))}
      {fieldError(error, fieldPrefix) ? (
        <p role="alert" className="font-medium text-accent">
          {fieldError(error, fieldPrefix)}
        </p>
      ) : null}
      <div>
        <Button
          ref={addMessage}
          strong
          className="-ml-2.5"
          onClick={() => onChange([...messages, newMessage()])}
        >
          Add message
        </Button>
      </div>
    </section>
  );
}
