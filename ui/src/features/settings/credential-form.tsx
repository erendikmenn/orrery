import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { type FormEvent, type RefObject, useEffect, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { Dialog } from "../../design/dialog.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { StateView } from "../../design/state-view.tsx";

export type Credential = components["schemas"]["ProviderCredential"];
type CredentialCreate = components["schemas"]["ProviderCredentialCreate"];
type CredentialUpdate = components["schemas"]["ProviderCredentialUpdate"];

/** Everything but the secret: what a mutation may hold in its cache. */
type Settings = Omit<CredentialCreate, "api_key" | "provider">;

/** What became of a save, for the line on the page. */
export type SaveOutcome = "created" | "saved" | "rotated" | "unchanged";

type HeaderRow = { rowId: number; name: string; value: string };

/** What the form holds, and the read it was filled in from: null for a new credential. */
type SaveRequest = { settings: Settings; baseline: Credential | null };

const FIELDS = [
  "name",
  "base_url",
  "default_model",
  "extra_headers",
  "requests_per_minute",
  "tokens_per_minute",
  "api_key",
];

export const credentialsKey = (workspaceId: string) =>
  workspaceKey(workspaceId, "provider-credentials");

function optionalNumber(text: string): number | undefined {
  const trimmed = text.trim();
  return trimmed === "" ? undefined : Number(trimmed);
}

function optionalText(text: string): string | undefined {
  const trimmed = text.trim();
  return trimmed === "" ? undefined : trimmed;
}

type ReadHeaders = { headers: [string, string][]; problem: null } | { problem: string };

/** The rows as headers. A row left blank is no header; names differ by more than case. */
function readHeaders(rows: HeaderRow[]): ReadHeaders {
  const headers: [string, string][] = [];
  const seen = new Set<string>();
  for (const row of rows) {
    const name = row.name.trim();
    const value = row.value.trim();
    if (name === "" && value === "") {
      continue;
    }
    if (name === "") {
      return { problem: "A header with a value needs a name." };
    }
    const lower = name.toLowerCase();
    if (seen.has(lower)) {
      return { problem: `Two headers are named ${name}. Keep one.` };
    }
    seen.add(lower);
    headers.push([name, value]);
  }
  return { headers, problem: null };
}

function sameHeaders(before: Record<string, string>, after: Record<string, string>): boolean {
  const names = Object.keys(before);
  return (
    names.length === Object.keys(after).length &&
    names.every((name) => Object.hasOwn(after, name) && before[name] === after[name])
  );
}

/**
 * Only what changed since the form was filled in, so a save does not write back what
 * someone else has changed since. `before` is the read the form started from, not a later one.
 */
function changesFrom(before: Credential, after: Settings): CredentialUpdate {
  const changes: CredentialUpdate = {};
  if (after.name !== before.name) {
    changes.name = after.name;
  }
  if (after.base_url !== before.base_url) {
    changes.base_url = after.base_url;
  }
  if ((after.default_model ?? null) !== (before.default_model ?? null)) {
    changes.default_model = after.default_model ?? null;
  }
  if (!sameHeaders(before.extra_headers, after.extra_headers ?? {})) {
    changes.extra_headers = after.extra_headers ?? {};
  }
  if ((after.requests_per_minute ?? null) !== (before.requests_per_minute ?? null)) {
    changes.requests_per_minute = after.requests_per_minute ?? null;
  }
  if ((after.tokens_per_minute ?? null) !== (before.tokens_per_minute ?? null)) {
    changes.tokens_per_minute = after.tokens_per_minute ?? null;
  }
  return changes;
}

function toRows(headers: Record<string, string>): HeaderRow[] {
  return Object.entries(headers).map(([name, value], index) => ({ rowId: index, name, value }));
}

const asText = (value: number | string | null | undefined) =>
  value === null || value === undefined ? "" : String(value);

type FormProps = {
  /** Null for a new credential. */
  credential: Credential | null;
  keyInput: RefObject<HTMLInputElement | null>;
  busy: boolean;
  error: unknown;
  onSubmit: (save: SaveRequest) => void;
  onCancel: () => void;
};

function CredentialForm({ credential, keyInput, busy, error, onSubmit, onCancel }: FormProps) {
  // Later reads move the dialog's copy, but what is typed here started from this one.
  const [baseline] = useState(credential);
  const [name, setName] = useState(credential?.name ?? "");
  const [baseUrl, setBaseUrl] = useState(credential?.base_url ?? "");
  const [defaultModel, setDefaultModel] = useState(asText(credential?.default_model));
  const [requests, setRequests] = useState(asText(credential?.requests_per_minute));
  const [tokens, setTokens] = useState(asText(credential?.tokens_per_minute));
  const [rows, setRows] = useState<HeaderRow[]>(() => toRows(credential?.extra_headers ?? {}));
  const [headerProblem, setHeaderProblem] = useState<string | null>(null);
  const [keyProblem, setKeyProblem] = useState<string | null>(null);
  const nextRowId = useRef(Object.keys(credential?.extra_headers ?? {}).length);
  const addHeaderButton = useRef<HTMLButtonElement>(null);
  const nameInput = useRef<HTMLInputElement>(null);
  const formElement = useRef<HTMLFormElement>(null);
  const saveButton = useRef<HTMLButtonElement>(null);
  const [refusals, setRefusals] = useState(0);

  // After a read, what held focus is gone. A new form gets this from the dialog.
  useEffect(() => {
    if (baseline !== null) {
      nameInput.current?.focus();
    }
  }, [baseline]);

  // On a phone the field a save was refused on can be far above Save, out of view, so
  // what is wrong comes into view and a marked field takes the focus. Section 7.8.
  useEffect(() => {
    if (!error && refusals === 0) {
      return;
    }
    const refusal = formElement.current?.querySelector('[role="alert"]');
    refusal?.parentElement?.querySelector<HTMLElement>('input[aria-invalid="true"]')?.focus();
    refusal?.scrollIntoView({ block: "nearest" });
  }, [error, refusals]);

  const updateRow = (rowId: number, change: Partial<HeaderRow>) =>
    setRows((current) => current.map((row) => (row.rowId === rowId ? { ...row, ...change } : row)));

  const submit = () => {
    if (busy) {
      return;
    }
    const read = readHeaders(rows);
    setHeaderProblem(read.problem);
    const secret = keyInput.current?.value ?? "";
    // A key of spaces is a paste gone wrong, never a key: empty keeps the stored one.
    const blank = secret.trim() === "" && (credential === null || secret !== "");
    setKeyProblem(
      blank
        ? credential === null
          ? "Enter the provider's API key."
          : "Enter a key, or leave this empty to keep the stored one."
        : null,
    );
    if (read.problem !== null || blank) {
      setRefusals((count) => count + 1);
      return;
    }
    const headers = Object.fromEntries(read.headers);
    onSubmit({
      settings: {
        name: name.trim(),
        base_url: baseUrl.trim(),
        default_model: optionalText(defaultModel),
        extra_headers: read.headers.length > 0 || credential !== null ? headers : undefined,
        requests_per_minute: optionalNumber(requests),
        tokens_per_minute: optionalNumber(tokens),
      },
      baseline,
    });
  };

  const handle = (event: FormEvent) => {
    event.preventDefault();
    submit();
  };

  return (
    <form ref={formElement} onSubmit={handle} className="flex flex-col gap-3">
      <TextField
        ref={nameInput}
        label="Name"
        required
        autoComplete="off"
        value={name}
        onChange={(event) => setName(event.target.value)}
        error={fieldError(error, "name")}
      />
      <TextField
        label="Base URL, up to but not including /chat/completions"
        required
        mono
        type="url"
        autoComplete="off"
        spellCheck={false}
        placeholder="https://api.openai.com/v1"
        value={baseUrl}
        onChange={(event) => setBaseUrl(event.target.value)}
        error={fieldError(error, "base_url")}
      />
      {/* Not controlled, and no name: React copies a controlled value into the DOM. */}
      <TextField
        ref={keyInput}
        label={credential === null ? "API key" : "New API key (empty keeps the stored one)"}
        required={credential === null}
        type="password"
        mono
        autoComplete="off"
        autoCorrect="off"
        autoCapitalize="off"
        spellCheck={false}
        error={keyProblem ?? fieldError(error, "api_key")}
      />
      <p className="text-muted">
        {credential === null
          ? "orrery stores the key encrypted and can never show it again."
          : "orrery never shows the stored key. Filling this in replaces it."}
      </p>
      <TextField
        label="Default model (optional)"
        mono
        autoComplete="off"
        spellCheck={false}
        value={defaultModel}
        onChange={(event) => setDefaultModel(event.target.value)}
        error={fieldError(error, "default_model")}
      />
      <div className="flex flex-wrap gap-3">
        <TextField
          label="Requests per minute (optional)"
          mono
          type="number"
          min={1}
          max={1_000_000}
          step={1}
          inputMode="numeric"
          value={requests}
          onChange={(event) => setRequests(event.target.value)}
          error={fieldError(error, "requests_per_minute")}
          className="min-w-0 flex-[1_1_180px]"
        />
        <TextField
          label="Tokens per minute (optional)"
          mono
          type="number"
          min={1}
          max={1_000_000_000}
          step={1}
          inputMode="numeric"
          value={tokens}
          onChange={(event) => setTokens(event.target.value)}
          error={fieldError(error, "tokens_per_minute")}
          className="min-w-0 flex-[1_1_180px]"
        />
      </div>
      <fieldset className="flex flex-col gap-2">
        <legend className="mb-1 text-label text-muted">Extra headers (optional)</legend>
        <p className="text-muted">
          Sent with every call, stored as written and shown here. They are not for secrets: the
          secret is the API key.
        </p>
        {rows.map((row, index) => (
          <div key={row.rowId} className="flex flex-wrap items-end gap-2">
            <TextField
              label={`Header ${index + 1} name`}
              mono
              autoComplete="off"
              spellCheck={false}
              value={row.name}
              onChange={(event) => updateRow(row.rowId, { name: event.target.value })}
              className="min-w-0 flex-[1_1_140px]"
            />
            <TextField
              label={`Header ${index + 1} value`}
              mono
              autoComplete="off"
              spellCheck={false}
              value={row.value}
              onChange={(event) => updateRow(row.rowId, { value: event.target.value })}
              className="min-w-0 flex-[1_1_140px]"
            />
            <Button
              aria-label={`Remove header ${index + 1}`}
              onClick={() => {
                setRows((current) => current.filter((other) => other.rowId !== row.rowId));
                addHeaderButton.current?.focus();
              }}
            >
              Remove
            </Button>
          </div>
        ))}
        <div>
          <Button
            ref={addHeaderButton}
            onClick={() => {
              // Read here: React may run the updater later, when the next id is already up.
              const rowId = nextRowId.current;
              nextRowId.current += 1;
              setRows((current) => [...current, { rowId, name: "", value: "" }]);
            }}
          >
            Add header
          </Button>
        </div>
        {(headerProblem ?? fieldError(error, "extra_headers")) ? (
          <p role="alert" className="font-medium text-accent">
            {headerProblem ?? fieldError(error, "extra_headers")}
          </p>
        ) : null}
      </fieldset>
      <FormFailure error={error} fields={FIELDS} onRetry={submit} focusOnRetry={saveButton} />
      <div className="flex flex-wrap justify-end gap-2">
        <Button aria-disabled={busy} onClick={() => !busy && onCancel()}>
          Cancel
        </Button>
        <Button ref={saveButton} type="submit" strong aria-disabled={busy}>
          {busy ? "Saving ..." : "Save credential"}
        </Button>
      </div>
    </form>
  );
}

type DialogProps = {
  workspaceId: string;
  /** Null for a new credential. */
  credentialId: string | null;
  onClose: () => void;
  onSaved: (outcome: SaveOutcome, name: string) => void;
};

/** Adds a credential, or edits one read again as the dialog opens. docs/ui.md section 7.8. */
export function CredentialDialog({ workspaceId, credentialId, onClose, onSaved }: DialogProps) {
  const queryClient = useQueryClient();
  const keyInput = useRef<HTMLInputElement>(null);

  const read = useQuery({
    queryKey: [...credentialsKey(workspaceId), credentialId],
    queryFn: () =>
      inWorkspace(workspaceId).get("/provider-credentials/{credential_id}", {
        path: { credential_id: credentialId as string },
      }),
    enabled: credentialId !== null,
    // Dropped as the dialog closes, so the form never starts from an earlier read.
    gcTime: 0,
    staleTime: 0,
  });
  const credential = read.data ?? null;

  const save = useMutation({
    // The secret is read here and not passed in: what a mutation is called with, and what
    // it returns, stays in its cache. docs/ui.md section 4.8.
    mutationFn: async ({ settings, baseline }: SaveRequest): Promise<SaveOutcome> => {
      const client = inWorkspace(workspaceId);
      const secret = keyInput.current?.value ?? "";
      if (credentialId === null) {
        await client.post("/provider-credentials", {
          body: { ...settings, provider: "openai_compatible", api_key: secret },
        });
        return "created";
      }
      if (baseline === null) {
        return "unchanged";
      }
      const changes = changesFrom(baseline, settings);
      const rotating = secret !== "";
      if (Object.keys(changes).length === 0 && !rotating) {
        return "unchanged";
      }
      await client.patch("/provider-credentials/{credential_id}", {
        path: { credential_id: credentialId },
        body: rotating ? { ...changes, api_key: secret } : changes,
        contentType: "application/merge-patch+json",
      });
      return rotating ? "rotated" : "saved";
    },
    onSuccess: (outcome, { settings }) => {
      void queryClient.invalidateQueries({ queryKey: credentialsKey(workspaceId) });
      onSaved(outcome, settings.name);
    },
    onError: (error) => {
      if (error instanceof ApiError && (error.status === 404 || error.status === 409)) {
        void queryClient.invalidateQueries({ queryKey: credentialsKey(workspaceId) });
      }
    },
  });

  return (
    <Dialog
      title={credentialId === null ? "New provider credential" : "Edit credential"}
      onClose={onClose}
      busy={save.isPending}
    >
      {credentialId !== null && read.isPending ? <StateView kind="loading" /> : null}
      {credentialId !== null && read.isError && read.data === undefined ? (
        <div className="-mx-5">
          <StateView kind="error" error={read.error} onRetry={() => void read.refetch()} />
        </div>
      ) : null}
      {/* While the read runs too: a touch screen has no Escape, and the page is inert. */}
      {credentialId !== null && credential === null ? (
        <div className="flex justify-end">
          <Button onClick={onClose}>Close</Button>
        </div>
      ) : null}
      {credentialId === null || credential !== null ? (
        <CredentialForm
          key={credential?.id ?? "new"}
          credential={credential}
          keyInput={keyInput}
          busy={save.isPending}
          error={save.error}
          onSubmit={(request) => save.mutate(request)}
          onCancel={onClose}
        />
      ) : null}
    </Dialog>
  );
}
