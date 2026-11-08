import type { ExactJson } from "../../api/json-text.ts";
import { memberOf, sourceOf } from "../../api/json-text.ts";
import type { components } from "../../api/schema.gen.ts";
import { MISSING, formatTokens } from "../../design/format.ts";
import { JsonBlock } from "../../design/json-block.tsx";
import { MonoValue } from "../../design/values.tsx";
import { Fact } from "../datasets/fact.tsx";
import type { Credential, Evaluator } from "./queries.ts";

type Schemas = components["schemas"];

/** A stored definition: the current evaluator, or one of its revisions. */
type Definition = {
  kind: string;
  config: Evaluator["config"];
  provider_credential_id?: string | null;
  feedback_keys?: string[];
};

function exactSection(exact: ExactJson<Definition>, member: string) {
  const config = memberOf(exact.root, "config");
  const node = config && memberOf(config, member);
  return node === undefined ? null : sourceOf(exact.text, node);
}

/** The definition, read-only, with its numbers and key order as stored. */
export function DefinitionView({
  exact,
  credentials,
}: {
  exact: ExactJson<Definition>;
  credentials: Credential[] | undefined;
}) {
  const definition = exact.value;
  if (definition.kind === "llm_judge") {
    const config = definition.config as Schemas["LlmJudgeConfig"];
    const credential = credentials?.find((item) => item.id === definition.provider_credential_id);
    const schema = exactSection(exact, "output_schema") ?? JSON.stringify(config.output_schema);
    return (
      <div className="flex min-w-0 flex-col gap-4">
        <section aria-label="Messages" className="flex min-w-0 flex-col gap-2">
          <h2 className="text-label font-medium text-muted">Messages</h2>
          {config.messages.map((message, index) => (
            // oxlint-disable-next-line react/no-array-index-key -- a stored definition does not reorder
            <div key={index} className="flex flex-col gap-1">
              <span className="font-mono text-label text-muted">{message.role}</span>
              <pre className="rounded-md bg-panel p-3 font-mono text-label leading-[1.55] wrap-anywhere whitespace-pre-wrap text-ink">
                {message.content}
              </pre>
            </div>
          ))}
        </section>
        <JsonBlock label="Output schema" text={schema} />
        <dl className="flex flex-wrap gap-x-6 gap-y-3">
          <Fact label="Model">
            <MonoValue>{config.model}</MonoValue>
          </Fact>
          <Fact label="Credential">
            <MonoValue>
              {credential?.name ?? definition.provider_credential_id ?? MISSING}
            </MonoValue>
          </Fact>
          <Fact label="Temperature">
            <MonoValue>{config.temperature ?? MISSING}</MonoValue>
          </Fact>
          <Fact label="Max tokens">
            <MonoValue>
              {config.max_tokens === undefined
                ? "1,024 (default)"
                : formatTokens(config.max_tokens)}
            </MonoValue>
          </Fact>
          <Fact label="Response format">
            <MonoValue>{config.response_format ?? "json_schema"}</MonoValue>
          </Fact>
          <Fact label="Comment field">
            <MonoValue>{config.comment_field ?? MISSING}</MonoValue>
          </Fact>
        </dl>
      </div>
    );
  }
  if (definition.kind === "code") {
    const config = definition.config as Schemas["CodeEvaluatorConfig"];
    return (
      <div className="flex min-w-0 flex-col gap-4">
        <p>
          Code runs in the worker, in a separate process with a time and memory limit.{" "}
          <span className="font-medium">This is not a security boundary</span>.
        </p>
        <section aria-label="Source" className="flex min-w-0 flex-col gap-1">
          <h2 className="text-label font-medium text-muted">Source</h2>
          <pre className="rounded-md bg-panel p-3 font-mono text-label leading-[1.55] wrap-anywhere whitespace-pre-wrap text-ink">
            {config.source}
          </pre>
        </section>
        <dl className="flex flex-wrap gap-x-6 gap-y-3">
          <Fact label="Timeout">
            <MonoValue>{config.timeout_seconds ?? 30} s</MonoValue>
          </Fact>
          <Fact label="Memory">
            <MonoValue>{config.memory_mb ?? 512} MB</MonoValue>
          </Fact>
          <Fact label="Feedback keys">
            <MonoValue>{definition.feedback_keys?.join(", ") || MISSING}</MonoValue>
          </Fact>
        </dl>
      </div>
    );
  }
  const raw = memberOf(exact.root, "config");
  return (
    <div className="flex min-w-0 flex-col gap-4">
      <p className="text-muted">
        This is a kind of evaluator this page has no form for. Its configuration is shown as stored.
      </p>
      <JsonBlock
        label="Configuration"
        text={raw === undefined ? JSON.stringify(definition.config) : sourceOf(exact.text, raw)}
      />
    </div>
  );
}
