import { useMutation, useQuery } from "@tanstack/react-query";
import { useEffect, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { type JsonNode, parseJson } from "../../api/json-lossless.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { FIELD, Field, TextField } from "../../design/field.tsx";
import { MISSING, formatDuration, formatTokens } from "../../design/format.ts";
import { StateView } from "../../design/state-view.tsx";
import type { DecodedRun } from "../../workers/decoders.ts";
import { CredentialField } from "../evaluators/evaluator-form.tsx";
import { useCredentials } from "../evaluators/queries.ts";
import { type Readable, readable } from "./readable.ts";
import { type Chat, type ChatMessage, chatOf, requestMessages } from "./rerun.ts";
import { runKey, useTraceFeedback } from "./use-trace.ts";
import { type Owner, useVerdictWrites } from "./verdict-section.tsx";
import { verdictsOf } from "./verdict.ts";
import { Refusal } from "./write-state.tsx";

type ChatResult = components["schemas"]["CredentialChatResult"];

/** What a payload says, as one text to set beside another. */
function saidIn(value: JsonNode | undefined): string | null {
  const read: Readable = value === undefined ? { kind: "none" } : readable(value);
  if (read.kind === "text") {
    return read.text;
  }
  if (read.kind === "none") {
    return null;
  }
  return read.messages
    .flatMap(({ text, toolCalls }) => [
      ...(text === "" ? [] : [text]),
      ...toolCalls.map((call) => `calls ${call.name}(${call.args})`),
    ])
    .join("\n");
}

/** Why a call came to nothing, and what the reader can do about it. */
function failureOf({ error, provider_status: status }: ChatResult): string {
  const said = error ?? "the provider gave no reason";
  const advice =
    status === 400 || status === 404
      ? " Check that this provider has the model under that name, and that the model takes the step's settings."
      : status === 401 || status === 403
        ? " The provider did not accept the credential."
        : status === 429
          ? " The provider is limiting calls. Wait a little and run it again."
          : "";
  return `${said.charAt(0).toUpperCase()}${said.slice(1)}.${advice}`;
}

function Side({
  title,
  facts,
  text,
  isNew = false,
}: {
  title: string;
  facts: string;
  text: string | null;
  isNew?: boolean;
}) {
  return (
    <section
      aria-label={title}
      className={`flex min-w-0 flex-col gap-1 rounded-md px-3 py-2 ${isNew ? "bg-wash" : "bg-bg"}`}
    >
      <h4 className={`text-label font-medium ${isNew ? "text-mark" : "text-muted"}`}>{title}</h4>
      <p className="max-h-96 overflow-auto leading-[1.5] wrap-anywhere whitespace-pre-wrap">
        {text === null || text === "" ? <span className="text-muted">Nothing.</span> : text}
      </p>
      <p className="text-label text-muted">{facts}</p>
    </section>
  );
}

/** The model, time and tokens of an answer, as far as they are known. */
const factsOf = (
  model: string | null | undefined,
  ms: number | null | undefined,
  tokens: number | null,
) =>
  [model, formatDuration(ms), tokens === null ? null : `${formatTokens(tokens)} tokens`]
    .filter((fact) => fact !== null && fact !== undefined && fact !== MISSING)
    .join(" · ");

/** The step's answer and the new one, and what to do with the new one. */
function Comparison({
  run,
  result,
  messages,
  owner,
}: {
  run: DecodedRun;
  result: ChatResult;
  /** What was sent, for taking it back to the agent's code. */
  messages: ChatMessage[];
  owner: Owner;
}) {
  const feedback = useTraceFeedback(owner.workspaceId, owner.traceId);
  const entries = feedback.data?.pages.flatMap((page) => page.items) ?? [];
  const verdict = verdictsOf(entries).get(owner.runId);
  const { say } = useVerdictWrites(owner, verdict);
  const [copied, setCopied] = useState<boolean | null>(null);
  const outputs = run.payloads.outputs;
  const before = outputs?.kind === "inline" ? saidIn(outputs.value) : null;
  const now = saidIn(parseJson(JSON.stringify(result.message)));
  const usage = result.usage;
  const kept = say.isSuccess || (now !== null && now !== "" && verdict?.expected === now);

  const copy = async () => {
    try {
      await navigator.clipboard.writeText(JSON.stringify(requestMessages(messages), null, 2));
      setCopied(true);
    } catch {
      // No clipboard on a page that is not a secure context.
      setCopied(false);
    }
  };

  return (
    <div className="flex flex-col gap-2">
      <Side
        title="Before"
        facts={factsOf(run.model, run.latency_ms, run.total_tokens ?? null)}
        text={
          before ??
          (outputs === undefined ? null : "The step's output is above. It is no single text.")
        }
      />
      <Side
        isNew
        title="Now"
        facts={factsOf(
          result.model,
          result.latency_ms,
          usage ? usage.prompt_tokens + usage.completion_tokens : null,
        )}
        text={now}
      />
      {result.finish_reason === "length" ? (
        <p className="text-muted">The answer stops where the step's token limit cut it.</p>
      ) : null}
      <div className="-ml-2.5 flex flex-wrap items-center gap-1">
        <Button
          strong
          waiting={kept || say.isPending || !feedback.isSuccess || now === null || now === ""}
          onClick={() => say.mutate({ score: 0, correction: now, comment: verdict?.why ?? null })}
        >
          Keep as the answer I wanted
        </Button>
        <Button onClick={() => void copy()}>Copy the messages</Button>
      </div>
      <output className="text-muted">
        {kept ? "Kept above, as what you wanted instead. " : null}
        {copied === null
          ? null
          : copied
            ? "Copied. Put them into your agent to make the change last."
            : "Copying is not available here."}
      </output>
      {say.isError ? <Refusal error={say.error} /> : null}
    </div>
  );
}

const rowsOf = (text: string) => Math.min(12, Math.max(2, text.split("\n").length + 1));

function MessageField({
  message,
  onChange,
}: {
  message: ChatMessage;
  onChange: (text: string) => void;
}) {
  // The height it opens with: one that grows under the typist moves what follows.
  const [rows] = useState(() => rowsOf(message.text));
  const onlyCalls = message.text === "" && message.toolCalls.length > 0;
  return (
    <li className="flex flex-col gap-1">
      {onlyCalls ? (
        <span className="text-label text-muted">{message.role}</span>
      ) : (
        <Field label={message.role}>
          <textarea
            rows={rows}
            value={message.text}
            onChange={(event) => onChange(event.target.value)}
            className={`${FIELD} h-auto resize-y py-2 leading-[1.5]`}
          />
        </Field>
      )}
      {message.toolCalls.map((call) => (
        <p key={call.id} className="font-mono text-label wrap-anywhere">
          <span className="text-muted">calls </span>
          {call.name}({call.args})
        </p>
      ))}
    </li>
  );
}

function RerunForm({
  chat,
  run,
  owner,
  onClose,
}: {
  chat: Chat;
  run: DecodedRun;
  owner: Owner;
  onClose: () => void;
}) {
  // A message has no id of its own, and one can be put in front of the others.
  const [messages, setMessages] = useState(() =>
    chat.messages.map((message, index) => ({ key: index, message })),
  );
  const credentials = useCredentials(owner.workspaceId);
  const items = credentials.data?.items ?? [];
  const [picked, setPicked] = useState("");
  const credentialId = picked === "" ? (items[0]?.id ?? "") : picked;
  const itsDefault = items.find((item) => item.id === credentialId)?.default_model ?? null;
  const [typedModel, setTypedModel] = useState<string | null>(null);
  const model = typedModel ?? run.model ?? itsDefault ?? "";
  const form = useRef<HTMLFormElement>(null);
  const closeButton = useRef<HTMLButtonElement>(null);
  const without = credentials.isSuccess && items.length === 0;
  // This opened by replacing a button, so the keyboard goes to what came in its place.
  useEffect(() => {
    if (document.activeElement === document.body || document.activeElement === null) {
      (form.current?.querySelector<HTMLElement>("textarea") ?? closeButton.current)?.focus();
    }
    // oxlint-disable-next-line react/exhaustive-effect-dependencies -- the change is when what held the keyboard is replaced
  }, [without]);

  const ask = useMutation({
    mutationFn: async (sent: ChatMessage[]) => {
      const result = await inWorkspace(owner.workspaceId).post(
        "/provider-credentials/{credential_id}/chat",
        {
          path: { credential_id: credentialId },
          body: { ...chat.settings, model: model.trim(), messages: requestMessages(sent) },
        },
      );
      return { result, sent };
    },
  });
  // Without a credential nothing here can be used, so only the way to one is shown.
  if (without) {
    return (
      <div className="flex flex-col gap-2 rounded-lg bg-side p-3">
        <CredentialField
          workspaceId={owner.workspaceId}
          value=""
          error={null}
          purpose="Running a step again calls its model with a provider credential, and this workspace has none yet."
          onChange={setPicked}
        />
        <div className="-ml-2.5">
          <Button ref={closeButton} onClick={onClose}>
            Close
          </Button>
        </div>
      </div>
    );
  }
  const ready = credentialId !== "" && model.trim() !== "";
  const answered = ask.data;

  return (
    <form
      ref={form}
      aria-label="Edit and run again"
      onSubmit={(event) => {
        event.preventDefault();
        if (ready && !ask.isPending) {
          ask.mutate(messages.map(({ message }) => message));
        }
      }}
      className="flex flex-col gap-3 rounded-lg bg-side p-3"
    >
      <h3 className="font-medium">Edit and run again</h3>
      <CredentialField
        workspaceId={owner.workspaceId}
        value={credentialId}
        error={null}
        onChange={setPicked}
      />
      <TextField
        label="Model"
        mono
        value={model}
        autoComplete="off"
        spellCheck={false}
        hint={
          itsDefault !== null && itsDefault !== model
            ? `This credential's own model is ${itsDefault}.`
            : undefined
        }
        onChange={(event) => setTypedModel(event.target.value)}
      />
      {messages.some(({ message }) => message.role === "system") ? null : (
        <div className="-ml-2.5">
          <Button
            onClick={() =>
              setMessages([
                { key: -1, message: { role: "system", text: "", toolCalls: [], answers: null } },
                ...messages,
              ])
            }
          >
            Add a system message
          </Button>
        </div>
      )}
      <ol className="flex flex-col gap-3">
        {messages.map(({ key, message }) => (
          <MessageField
            key={key}
            message={message}
            onChange={(text) =>
              setMessages(
                messages.map((entry) =>
                  entry.key === key ? { key, message: { ...message, text } } : entry,
                ),
              )
            }
          />
        ))}
      </ol>
      {chat.toolCount > 0 ? (
        <p className="text-muted">
          {chat.toolCount === 1 ? "The step's tool goes" : `The step's ${chat.toolCount} tools go`}{" "}
          with it. If the model asks for one, you see the request, and nothing is run.
        </p>
      ) : null}
      {chat.leftOut.length > 0 ? (
        <p className="text-muted">
          Not sent, because this kind of call has no place for it: {chat.leftOut.join(", ")}.
        </p>
      ) : null}
      <p className="text-muted">
        Only this step runs, once, and the provider charges for it. The trace stays as it is.
      </p>
      {ask.isError ? <Refusal error={ask.error} /> : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button strong type="submit" waiting={ask.isPending || !ready}>
          {answered ? "Run it again" : "Run it"}
        </Button>
        <Button onClick={onClose}>Close</Button>
        <output className="text-muted">{ask.isPending ? "Waiting for the model ..." : null}</output>
      </div>
      {answered === undefined || ask.isPending ? null : answered.result.ok ? (
        <Comparison run={run} result={answered.result} messages={answered.sent} owner={owner} />
      ) : (
        <p role="alert" className="rounded-md bg-soft px-3 py-2.5 wrap-anywhere text-accent">
          {failureOf(answered.result)}
        </p>
      )}
    </form>
  );
}

/** A long input is stored apart and read when it is wanted. */
function useInput(run: DecodedRun, { workspaceId, traceId, runId }: Owner, wanted: boolean) {
  const inputs = run.payloads.inputs;
  const stored = useQuery({
    queryKey: [...runKey(workspaceId, traceId, runId), "payload", "inputs", "value"],
    queryFn: async ({ signal }) =>
      parseJson(
        await inWorkspace(workspaceId).getText("/runs/{run_id}/payloads/{field}", {
          path: { run_id: runId, field: "inputs" },
          query: { trace_id: traceId },
          signal,
        }),
      ),
    enabled: wanted && inputs?.kind === "offloaded",
    structuralSharing: false,
    staleTime: Infinity,
  });
  return { value: inputs?.kind === "inline" ? inputs.value : stored.data, stored };
}

/**
 * A model step again, with other words: what it was told, open to change, and the new
 * answer beside the first. docs/ui.md section 7.4.
 */
export function RerunSection({ run, ...owner }: Owner & { run: DecodedRun }) {
  const [open, setOpen] = useState(false);
  const { value, stored } = useInput(run, owner, open);
  const extra = run.payloads.extra;
  const settings = extra?.kind === "inline" ? extra.value : undefined;
  const chat = useMemo(
    () => (value === undefined ? undefined : chatOf(value, settings)),
    [value, settings],
  );
  const opener = useRef<HTMLButtonElement>(null);
  const closed = useRef(false);
  // The form took the place of the button that opened it, so the keyboard goes back there.
  useEffect(() => {
    if (!open && closed.current) {
      opener.current?.focus();
    }
  }, [open]);

  const inputs = run.payloads.inputs;
  // Whether a stored input reads as a conversation is known only once it was asked for.
  if (run.run_type !== "llm" || !inputs || (chat === null && inputs.kind === "inline")) {
    return null;
  }
  if (!open) {
    return (
      <div className="-ml-2.5">
        <Button ref={opener} strong onClick={() => setOpen(true)}>
          Edit and run again
        </Button>
      </div>
    );
  }
  const close = () => {
    closed.current = true;
    setOpen(false);
  };
  if (chat === undefined) {
    return stored.isError ? (
      <StateView kind="error" error={stored.error} onRetry={() => void stored.refetch()} />
    ) : (
      <StateView kind="loading" />
    );
  }
  if (chat === null) {
    return (
      <p className="text-muted">
        This step's input does not read as a conversation, so it cannot run again from here.
      </p>
    );
  }
  return <RerunForm chat={chat} run={run} owner={owner} onClose={close} />;
}
