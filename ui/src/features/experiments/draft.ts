import { type MessageDraft, newMessage } from "../evaluators/draft.ts";
import type { ExperimentCreate } from "./queries.ts";

/** What the form holds. `version` is "" for the latest, `version:N` or `tag:NAME`. */
export type ExperimentDraft = {
  name: string;
  dataset_id: string;
  version: string;
  splits: string[];
  credential_id: string;
  model: string;
  messages: MessageDraft[];
  temperature: string;
  max_tokens: string;
  evaluator_ids: string[];
  repetitions: string;
  max_concurrency: string;
};

export function emptyDraft(dataset = ""): ExperimentDraft {
  return {
    name: "",
    dataset_id: dataset,
    version: "",
    splits: [],
    credential_id: "",
    model: "",
    messages: [newMessage()],
    temperature: "",
    max_tokens: "",
    evaluator_ids: [],
    repetitions: "1",
    max_concurrency: "10",
  };
}

type NumberField = "target.temperature" | "target.max_tokens" | "repetitions" | "max_concurrency";

/** Problems only the browser can see: picks not made, text that is no number. */
export type ExperimentDraftErrors = Partial<
  Record<NumberField | "dataset_id" | "target.provider_credential_id", string>
>;

export type ExperimentWriteResult =
  { ok: true; write: ExperimentCreate } | { ok: false; errors: ExperimentDraftErrors };

function readNumber(
  text: string,
  field: NumberField,
  errors: ExperimentDraftErrors,
  whole: boolean,
): number | undefined {
  const trimmed = text.trim();
  if (trimmed === "") {
    return undefined;
  }
  const number = Number(trimmed);
  if (!Number.isFinite(number)) {
    errors[field] = "Must be a number.";
    return undefined;
  }
  if (whole && !Number.isInteger(number)) {
    errors[field] = "Must be a whole number.";
    return undefined;
  }
  return number;
}

/** A count left empty is refused rather than sent as the contract's default. */
function readRequired(
  text: string,
  field: NumberField,
  errors: ExperimentDraftErrors,
): number | undefined {
  if (text.trim() === "") {
    errors[field] = "Enter a whole number.";
    return undefined;
  }
  return readNumber(text, field, errors, true);
}

function versionFields(version: string): Pick<ExperimentCreate, "dataset_version" | "dataset_tag"> {
  if (version.startsWith("version:")) {
    return { dataset_version: Number(version.slice("version:".length)) };
  }
  return version.startsWith("tag:") ? { dataset_tag: version.slice("tag:".length) } : {};
}

/** The body of a create, or what must be fixed first. The server checks everything else. */
export function writeFromDraft(draft: ExperimentDraft): ExperimentWriteResult {
  const errors: ExperimentDraftErrors = {};
  if (draft.dataset_id === "") {
    errors.dataset_id = "Choose a dataset.";
  }
  if (draft.credential_id === "") {
    errors["target.provider_credential_id"] = "Choose a credential.";
  }
  const temperature = readNumber(draft.temperature, "target.temperature", errors, false);
  const maxTokens = readNumber(draft.max_tokens, "target.max_tokens", errors, true);
  const repetitions = readRequired(draft.repetitions, "repetitions", errors);
  const maxConcurrency = readRequired(draft.max_concurrency, "max_concurrency", errors);
  if (Object.keys(errors).length > 0) {
    return { ok: false, errors };
  }
  const name = draft.name.trim();
  return {
    ok: true,
    write: {
      ...(name === "" ? {} : { name }),
      dataset_id: draft.dataset_id,
      ...versionFields(draft.version),
      ...(draft.splits.length > 0 ? { splits: draft.splits } : {}),
      target: {
        kind: "chat_completion",
        provider_credential_id: draft.credential_id,
        model: draft.model.trim(),
        messages: draft.messages.map(({ role, content }) => ({ role, content })),
        ...(temperature === undefined ? {} : { temperature }),
        ...(maxTokens === undefined ? {} : { max_tokens: maxTokens }),
      },
      evaluator_ids: draft.evaluator_ids,
      repetitions: repetitions as number,
      max_concurrency: maxConcurrency as number,
    },
  };
}
