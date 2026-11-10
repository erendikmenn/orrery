import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useParams } from "@tanstack/react-router";
import { type FormEvent, type RefObject, useId, useMemo, useRef, useState } from "react";

import { storedApiKey } from "../../api/auth.ts";
import { inWorkspace } from "../../api/client.ts";
import { workspaceKey } from "../../api/query-client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { DataTable, type DataColumn } from "../../design/data-table.tsx";
import { ConfirmDialog, Dialog } from "../../design/dialog.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { SettingsFrame } from "./frame.tsx";

type ApiKey = components["schemas"]["ApiKey"];

/** The one time a key's secret exists on this page. docs/ui.md section 4.8. */
type RevealedKey = { key: string; name: string };

// A table's minimum width is its tracks, the 12 px gaps and 24 px of row padding.
const ACTIVE_GRID = "minmax(160px, 2fr) 150px 100px 100px 130px 80px";
const ACTIVE_MIN_WIDTH = 804;
const REVOKED_GRID = "minmax(160px, 2fr) 150px 100px 100px 100px";
const REVOKED_MIN_WIDTH = 682;

/** Whether this browser is signed in with the key of this row: the prefix identifies it. */
function isKeyInUse(item: ApiKey): boolean {
  return storedApiKey()?.startsWith(`${item.prefix}_`) ?? false;
}

/** A date input means the end of that day in UTC. The contract wants a timestamp. */
function expiryTimestamp(date: string): string | undefined {
  return date === "" ? undefined : `${date}T23:59:59.000000Z`;
}

/** Null means it never expires. A past date is a fact about the key, not an error. */
function Expiry({ value, now }: { value: string | null | undefined; now: number }) {
  if (value === null || value === undefined) {
    return <span className="text-muted">never</span>;
  }
  const expired = Date.parse(value) <= now;
  return (
    <time dateTime={value} title={value}>
      {expired ? "expired " : ""}
      {value.slice(0, 10)}
    </time>
  );
}

function CopyKey({ value }: { value: string }) {
  const [copied, setCopied] = useState<boolean | null>(null);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      setCopied(true);
    } catch {
      // No clipboard on a page that is not a secure context.
      setCopied(false);
    }
  };
  return (
    <div className="flex items-center gap-3">
      <Button strong onClick={() => void copy()}>
        Copy
      </Button>
      <output className="text-muted">
        {copied === null
          ? null
          : copied
            ? "Copied."
            : "Copying is not available here. Select the key and copy it yourself."}
      </output>
    </div>
  );
}

function RevealDialog({
  revealed,
  onClose,
  focusAfterClose,
}: {
  revealed: RevealedKey;
  onClose: () => void;
  focusAfterClose: RefObject<HTMLElement | null>;
}) {
  const warningId = useId();
  return (
    <Dialog
      title="Your new API key"
      onClose={onClose}
      focusAfterClose={focusAfterClose}
      describedBy={warningId}
    >
      <div className="flex flex-col gap-3">
        <p id={warningId} className="font-medium text-accent">
          This is the only time this key is shown. Copy it now and keep it somewhere safe.
        </p>
        <label className="flex flex-col gap-1 text-label text-muted">
          API key {revealed.name}
          <textarea
            readOnly
            autoComplete="off"
            spellCheck={false}
            rows={3}
            value={revealed.key}
            className="w-full resize-none rounded-md border border-muted bg-panel px-3 py-2 font-mono text-label break-all text-ink"
          />
        </label>
        <CopyKey value={revealed.key} />
      </div>
      <div className="mt-4 flex justify-end">
        <Button strong onClick={onClose}>
          Done
        </Button>
      </div>
    </Dialog>
  );
}

function CreateKeyForm({
  workspaceId,
  nameInput,
  onCreated,
}: {
  workspaceId: string;
  nameInput: RefObject<HTMLInputElement | null>;
  onCreated: (revealed: RevealedKey) => void;
}) {
  const queryClient = useQueryClient();
  const [name, setName] = useState("");
  const [expires, setExpires] = useState("");
  const [today] = useState(() => new Date().toISOString().slice(0, 10));

  const createButton = useRef<HTMLButtonElement>(null);
  const create = useMutation({
    // The response holds the secret, and what a mutation returns stays in its cache: so
    // the secret goes to the component and this returns nothing. docs/ui.md section 4.8.
    mutationFn: async (input: components["schemas"]["ApiKeyCreate"]) => {
      const { key } = await inWorkspace(workspaceId).post("/api-keys", { body: input });
      setName("");
      setExpires("");
      onCreated({ key, name: input.name });
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: workspaceKey(workspaceId, "api-keys") });
    },
  });

  // The contract's default role: this form offers no other, and `role` is required in
  // the generated type because it has a default.
  const request = () => ({
    name: name.trim(),
    expires_at: expiryTimestamp(expires),
    role: "member" as const,
  });

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!create.isPending) {
      create.mutate(request());
    }
  };

  return (
    <form onSubmit={submit} className="flex flex-col gap-3 px-5">
      <div className="flex flex-wrap items-end gap-3">
        <TextField
          ref={nameInput}
          label="Key name"
          required
          autoComplete="off"
          value={name}
          onChange={(event) => setName(event.target.value)}
          error={fieldError(create.error, "name")}
          className="min-w-0 flex-[1_1_220px]"
        />
        <TextField
          label="Expires on (UTC, optional)"
          type="date"
          min={today}
          mono
          value={expires}
          onChange={(event) => setExpires(event.target.value)}
          error={fieldError(create.error, "expires_at")}
          className="min-w-0 flex-[0_1_200px]"
        />
        <Button ref={createButton} type="submit" strong aria-disabled={create.isPending}>
          {create.isPending ? "Creating ..." : "Create key"}
        </Button>
      </div>
      <FormFailure
        error={create.error}
        fields={["name", "expires_at"]}
        onRetry={() => create.mutate(request())}
        focusOnRetry={createButton}
      />
    </form>
  );
}

const nameCell = (item: ApiKey) => <span title={item.name}>{item.name}</span>;
const prefixCell = (item: ApiKey) => <MonoValue>{item.prefix}</MonoValue>;

function activeKeyColumns(now: number, onRevoke: (item: ApiKey) => void): DataColumn<ApiKey>[] {
  return [
    {
      id: "name",
      header: "Name",
      cell: (item) => (
        <span className="flex gap-2">
          <span title={item.name} className="min-w-0 truncate">
            {item.name}
          </span>
          {isKeyInUse(item) ? <span className="flex-none text-muted">in use here</span> : null}
        </span>
      ),
    },
    { id: "prefix", header: "Prefix", cell: prefixCell },
    {
      id: "created",
      header: "Created",
      cell: (item) => <TimeAgo value={item.created_at} now={now} />,
    },
    {
      id: "used",
      header: "Last used",
      cell: (item) => <TimeAgo value={item.last_used_at} now={now} />,
    },
    {
      id: "expires",
      header: "Expires",
      cell: (item) => <Expiry value={item.expires_at} now={now} />,
    },
    {
      id: "revoke",
      header: "Actions",
      cell: (item) => (
        <Button onClick={() => onRevoke(item)} aria-label={`Revoke ${item.name}`}>
          Revoke
        </Button>
      ),
    },
  ];
}

function revokedKeyColumns(now: number): DataColumn<ApiKey>[] {
  return [
    { id: "name", header: "Name", cell: nameCell },
    { id: "prefix", header: "Prefix", cell: prefixCell },
    {
      id: "created",
      header: "Created",
      cell: (item) => <TimeAgo value={item.created_at} now={now} />,
    },
    {
      id: "used",
      header: "Last used",
      cell: (item) => <TimeAgo value={item.last_used_at} now={now} />,
    },
    {
      id: "revoked",
      header: "Revoked",
      cell: (item) => <TimeAgo value={item.revoked_at} now={now} />,
    },
  ];
}

function KeysLists({
  active,
  revoked,
  now,
  onRevoke,
}: {
  active: ApiKey[];
  revoked: ApiKey[];
  now: number;
  onRevoke: (item: ApiKey) => void;
}) {
  const activeColumns = useMemo(() => activeKeyColumns(now, onRevoke), [now, onRevoke]);
  const revokedColumns = useMemo(() => revokedKeyColumns(now), [now]);

  return (
    <>
      {active.length > 0 ? (
        <DataTable
          label="API keys"
          columns={activeColumns}
          data={active}
          getRowId={(item) => item.id}
          template={ACTIVE_GRID}
          minWidth={ACTIVE_MIN_WIDTH}
        />
      ) : (
        <StateView kind="empty" title="No active keys">
          Create one above. An SDK on another host needs one to send traces here.
        </StateView>
      )}
      {revoked.length > 0 ? (
        <section aria-labelledby="revoked-keys" className="flex min-h-64 flex-1 flex-col gap-1">
          <h2 id="revoked-keys" className="px-5 text-label font-medium text-muted">
            Revoked
          </h2>
          <DataTable
            label="Revoked API keys"
            columns={revokedColumns}
            data={revoked}
            getRowId={(item) => item.id}
            template={REVOKED_GRID}
            minWidth={REVOKED_MIN_WIDTH}
          />
        </section>
      ) : null}
    </>
  );
}

/** The workspace's API keys. docs/ui.md section 7.8. */
export function ApiKeysPage() {
  const { workspaceId } = useParams({ from: "/w/$workspaceId/settings/api-keys" });
  const queryClient = useQueryClient();
  const queryKey = workspaceKey(workspaceId, "api-keys");
  const keys = useQuery({
    queryKey,
    queryFn: () => inWorkspace(workspaceId).get("/api-keys"),
  });

  const [revealed, setRevealed] = useState<RevealedKey | null>(null);
  const [revoking, setRevoking] = useState<ApiKey | null>(null);
  const nameInput = useRef<HTMLInputElement>(null);
  // Where focus goes after a revoke: the row and its button are gone from the list.
  const afterRevoke = useRef<HTMLElement | null>(null);

  const revoke = useMutation({
    mutationFn: (item: ApiKey) =>
      inWorkspace(workspaceId).delete("/api-keys/{api_key_id}", {
        path: { api_key_id: item.id },
      }),
    onSuccess: () => {
      afterRevoke.current = nameInput.current;
      setRevoking(null);
      void queryClient.invalidateQueries({ queryKey });
    },
    onError: () => {
      void queryClient.invalidateQueries({ queryKey });
    },
  });

  const items = keys.data?.items;
  const active = useMemo(() => items?.filter((item) => !item.revoked_at) ?? [], [items]);
  const revoked = useMemo(() => items?.filter((item) => item.revoked_at) ?? [], [items]);
  // When the list was read, so the times do not move between renders.
  const now = keys.dataUpdatedAt;
  const askRevoke = (item: ApiKey) => {
    revoke.reset();
    afterRevoke.current = null;
    setRevoking(item);
  };

  return (
    <SettingsFrame title="API keys">
      <div className="flex flex-1 flex-col gap-4 pt-4">
        <CreateKeyForm workspaceId={workspaceId} nameInput={nameInput} onCreated={setRevealed} />
        {keys.isPending ? <StateView kind="loading" /> : null}
        {keys.isError && items === undefined ? (
          <StateView kind="error" error={keys.error} onRetry={() => void keys.refetch()} />
        ) : null}
        {keys.isError && items !== undefined ? (
          <StaleNote error={keys.error} onRetry={() => void keys.refetch()} />
        ) : null}
        {items !== undefined && items.length === 0 ? (
          <StateView kind="empty" title="No API keys yet">
            In local mode none are needed to use the UI. An SDK on another host needs one.
          </StateView>
        ) : null}
        {items !== undefined && items.length > 0 ? (
          <KeysLists active={active} revoked={revoked} now={now} onRevoke={askRevoke} />
        ) : null}
      </div>
      {revealed ? (
        <RevealDialog
          revealed={revealed}
          onClose={() => setRevealed(null)}
          focusAfterClose={nameInput}
        />
      ) : null}
      {revoking ? (
        <ConfirmDialog
          title="Revoke this key?"
          confirmLabel="Revoke key"
          busyLabel="Revoking ..."
          busy={revoke.isPending}
          error={revoke.error}
          onConfirm={() => revoke.mutate(revoking)}
          onClose={() => setRevoking(null)}
          focusAfterClose={afterRevoke}
        >
          <p>
            <span className="font-medium">{revoking.name}</span>{" "}
            <MonoValue>{revoking.prefix}</MonoValue> stops working at once. This cannot be undone.
          </p>
          {isKeyInUse(revoking) ? (
            <p className="font-medium text-accent">
              This is the key this browser is signed in with. Revoking it signs you out: the next
              request is refused.
            </p>
          ) : null}
        </ConfirmDialog>
      ) : null}
    </SettingsFrame>
  );
}
