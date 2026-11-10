import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { type FormEvent, useEffect, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { ConfirmDialog } from "../../design/dialog.tsx";
import { TextField } from "../../design/field.tsx";
import { MISSING } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { Fact } from "../datasets/fact.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { UnderLabel } from "../datasets/under-label.tsx";
import { DefinitionView } from "./definition-view.tsx";
import { type Draft, draftFromEvaluator } from "./draft.ts";
import { EvaluatorForm } from "./evaluator-form.tsx";
import {
  type EvaluatorRule,
  type EvaluatorWrite,
  evaluatorKey,
  evaluatorsKey,
  useCredentials,
  useEvaluator,
  useEvaluatorRevision,
  useEvaluatorRules,
} from "./queries.ts";
import { TestDialog } from "./test-dialog.tsx";

const FROM = "/w/$workspaceId/evaluators/$evaluatorId";
const RULES_GRID = "minmax(160px, 2fr) 90px 90px 70px";
const RULES_MIN_WIDTH = 410;

function ruleColumns(workspaceId: string): DataColumn<EvaluatorRule>[] {
  return [
    {
      id: "name",
      header: "Rule",
      opensRow: true,
      cell: (row) => (
        <Link
          to="/w/$workspaceId/rules/$ruleId"
          params={{ workspaceId, ruleId: row.id }}
          className={ROW_LINK}
        >
          {row.name}
        </Link>
      ),
    },
    {
      id: "target",
      header: "Target",
      cell: (row) => <MonoValue>{row.target_kind}</MonoValue>,
    },
    {
      id: "sampling",
      header: "Sampling",
      align: "right",
      cell: (row) => <MonoValue>{row.sampling_rate}</MonoValue>,
    },
    {
      id: "enabled",
      header: "On",
      cell: (row) => <span className="text-muted">{row.enabled ? "on" : "off"}</span>,
    },
  ];
}

const ruleId = (rule: EvaluatorRule) => rule.id;

function RulesPanel({ workspaceId, evaluatorId }: { workspaceId: string; evaluatorId: string }) {
  const { rules, rows } = useEvaluatorRules(workspaceId, evaluatorId);
  const columns = useMemo(() => ruleColumns(workspaceId), [workspaceId]);
  return (
    <section aria-label="Rules" className="flex flex-col gap-2">
      <h2 className="text-label font-medium text-muted">Rules</h2>
      {rules.isError && rows.length > 0 ? (
        <StaleNote
          error={rules.error}
          onRetry={() => (rules.isFetchNextPageError ? rules.fetchNextPage() : rules.refetch())}
        />
      ) : null}
      {rows.length > 0 ? (
        <div className="-mx-2 flex h-56 flex-col">
          <DataTable
            label="Rules of this evaluator"
            columns={columns}
            data={rows}
            getRowId={ruleId}
            template={RULES_GRID}
            minWidth={RULES_MIN_WIDTH}
            hasMore={rules.hasNextPage}
            loadingMore={rules.isFetchingNextPage}
            onLoadMore={rules.isFetchNextPageError ? undefined : rules.fetchNextPage}
            listKey={evaluatorId}
          />
        </div>
      ) : rules.isPending ? (
        <StateView kind="loading" />
      ) : rules.isError ? (
        <StateView kind="error" error={rules.error} onRetry={() => rules.refetch()} />
      ) : (
        <div className="-mx-5">
          <StateView kind="empty" title="No rule uses this evaluator">
            <Link
              to="/w/$workspaceId/rules"
              params={{ workspaceId }}
              search={{ create: true, evaluator: evaluatorId }}
              className={STANDALONE_LINK}
            >
              Create a rule
            </Link>
          </StateView>
        </div>
      )}
    </section>
  );
}

function DeleteDialog({
  workspaceId,
  evaluatorId,
  name,
  onClose,
}: {
  workspaceId: string;
  evaluatorId: string;
  name: string;
  onClose: () => void;
}) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/evaluators/{evaluator_id}", {
        path: { evaluator_id: evaluatorId },
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: evaluatorsKey(workspaceId) });
      queryClient.removeQueries({ queryKey: evaluatorKey(workspaceId, evaluatorId) });
      void navigate({ to: "/w/$workspaceId/evaluators", params: { workspaceId } });
    },
  });
  return (
    <ConfirmDialog
      title="Delete evaluator"
      confirmLabel="Delete evaluator"
      busyLabel="Deleting ..."
      busy={remove.isPending}
      error={remove.error}
      onConfirm={() => remove.mutate()}
      onClose={onClose}
    >
      <p>
        Delete <span className="font-medium">{name}</span>? Its rules are deleted too, and their
        queued jobs are cancelled. Jobs already running finish.
      </p>
    </ConfirmDialog>
  );
}

function RevisionNav({
  workspaceId,
  evaluatorId,
  reading,
  latest,
}: {
  workspaceId: string;
  evaluatorId: string;
  reading: number;
  latest: number;
}) {
  const navigate = useNavigate();
  const [refused, setRefused] = useState(false);
  const [text, setText] = useState(String(reading));
  const [shownFor, setShownFor] = useState(reading);
  if (shownFor !== reading) {
    setShownFor(reading);
    setText(String(reading));
    setRefused(false);
  }
  const olderLink = useRef<HTMLAnchorElement>(null);
  const newerLink = useRef<HTMLAnchorElement>(null);
  const followed = useRef(false);
  const link = (revision: number) => ({
    to: "/w/$workspaceId/evaluators/$evaluatorId" as const,
    params: { workspaceId, evaluatorId },
    search: revision === latest ? {} : { revision },
    className: STANDALONE_LINK,
    onClick: () => {
      followed.current = true;
    },
  });

  // At either end the link just followed goes away: the one that stays takes focus.
  useEffect(() => {
    if (!followed.current) {
      return;
    }
    followed.current = false;
    const active = document.activeElement;
    if (active === null || active === document.body || !active.isConnected) {
      (reading > 1 ? olderLink : newerLink).current?.focus();
    }
  }, [reading]);

  const goTo = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const value = Number(text);
    const valid = Number.isInteger(value) && value >= 1 && value <= latest;
    setRefused(!valid);
    if (valid) {
      void navigate({
        to: "/w/$workspaceId/evaluators/$evaluatorId",
        params: { workspaceId, evaluatorId },
        search: value === latest ? {} : { revision: value },
      });
    }
  };

  return (
    <section aria-label="Revisions" className="flex flex-col gap-2">
      <h2 className="text-label font-medium text-muted">Revisions</h2>
      <output className="block text-muted">
        Reading revision <MonoValue>{reading}</MonoValue> of <MonoValue>{latest}</MonoValue>
        {reading === latest ? ", the current one" : ", read-only"}
      </output>
      {latest > 1 ? (
        <div className="flex flex-wrap items-start gap-x-4 gap-y-2">
          <UnderLabel>
            <div className="flex flex-wrap gap-x-4">
              {reading > 1 ? (
                <Link ref={olderLink} {...link(reading - 1)}>
                  Older
                </Link>
              ) : null}
              {reading < latest ? (
                <Link ref={newerLink} {...link(reading + 1)}>
                  Newer
                </Link>
              ) : null}
              {reading < latest ? <Link {...link(latest)}>Current</Link> : null}
            </div>
          </UnderLabel>
          <form onSubmit={goTo} noValidate className="flex items-start gap-2">
            <TextField
              label="Revision"
              name="revision"
              inputMode="numeric"
              autoComplete="off"
              mono
              className="w-40"
              value={text}
              onChange={(event) => setText(event.target.value)}
              error={refused ? `Enter a number from 1 to ${latest}.` : null}
            />
            <UnderLabel>
              <Button type="submit">Read</Button>
            </UnderLabel>
          </form>
        </div>
      ) : null}
    </section>
  );
}

export function EvaluatorPage() {
  const { workspaceId, evaluatorId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const queryClient = useQueryClient();
  const evaluator = useEvaluator(workspaceId, evaluatorId);
  const credentials = useCredentials(workspaceId, {
    enabled: evaluator.data?.value.kind === "llm_judge",
  });
  const [now] = useState(() => Date.now());
  const [editing, setEditing] = useState(false);
  const [testing, setTesting] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const editButton = useRef<HTMLButtonElement>(null);
  const nameField = useRef<HTMLInputElement>(null);
  const returnFocus = useRef(false);

  const exact = evaluator.data;
  const latest = exact?.value.revision;
  const pinned = search.revision;
  const older =
    pinned !== undefined && latest !== undefined && pinned !== latest ? pinned : undefined;
  const revision = useEvaluatorRevision(workspaceId, evaluatorId, older);

  const save = useMutation({
    mutationFn: (body: EvaluatorWrite) =>
      inWorkspace(workspaceId).put("/evaluators/{evaluator_id}", {
        path: { evaluator_id: evaluatorId },
        body,
      }),
    onSuccess: (saved) => {
      void queryClient.invalidateQueries({ queryKey: evaluatorKey(workspaceId, evaluatorId) });
      void queryClient.invalidateQueries({ queryKey: evaluatorsKey(workspaceId) });
      returnFocus.current = true;
      setEditing(false);
      setNotice(`Saved as revision ${saved.revision}.`);
      void navigate({ to: ".", search: {}, replace: true });
    },
  });

  // Focus follows the control that went away, once the page has changed.
  useEffect(() => {
    if (editing) {
      nameField.current?.focus();
    } else if (returnFocus.current) {
      returnFocus.current = false;
      editButton.current?.focus();
    }
  }, [editing]);

  const startEditing = () => {
    setNotice(null);
    save.reset();
    setEditing(true);
  };

  const definitionMissing =
    older !== undefined &&
    revision.isError &&
    revision.error instanceof ApiError &&
    revision.error.status === 404;

  const value = exact?.value;
  // The revision being read has its own name and keys; the current ones are not its.
  const read = older === undefined ? value : revision.data?.value;
  const readAt = older === undefined ? value?.updated_at : revision.data?.value.created_at;
  const editable = value?.kind === "llm_judge" || value?.kind === "code";
  const draft: Draft | null = useMemo(
    () => (exact && editing && editable ? draftFromEvaluator(exact) : null),
    [exact, editing, editable],
  );

  return (
    <>
      <PageHeader title={read?.name ?? value?.name ?? "Evaluator"}>
        <Link
          to="/w/$workspaceId/evaluators"
          params={{ workspaceId }}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          All evaluators
        </Link>
      </PageHeader>
      <LiveNote className="px-5 pt-2 text-ink">{notice}</LiveNote>
      <LiveNote className="pt-2">
        {evaluator.isError && exact ? (
          <StaleNote error={evaluator.error} onRetry={() => void evaluator.refetch()} />
        ) : null}
      </LiveNote>
      {value === undefined || exact === undefined ? (
        evaluator.isError ? (
          <StateView kind="error" error={evaluator.error} onRetry={() => evaluator.refetch()} />
        ) : (
          <StateView kind="loading" />
        )
      ) : draft ? (
        <EvaluatorForm
          workspaceId={workspaceId}
          initial={draft}
          lockedKind
          save={save}
          saveLabel="Save"
          savingLabel="Saving ..."
          saveNote={`Saving writes revision ${value.revision + 1}. Earlier revisions stay readable.`}
          nameRef={nameField}
          onCancel={() => {
            returnFocus.current = true;
            setEditing(false);
          }}
        />
      ) : (
        <div className="flex max-w-3xl flex-col gap-5 px-5 py-4">
          <div className="-ml-2.5 flex flex-wrap items-center gap-2">
            {older === undefined && editable ? (
              <Button ref={editButton} strong onClick={startEditing}>
                Edit
              </Button>
            ) : null}
            {older === undefined ? <Button onClick={() => setTesting(true)}>Test</Button> : null}
            <Button onClick={() => setDeleting(true)}>Delete</Button>
          </div>
          <dl className="flex flex-wrap gap-x-6 gap-y-3">
            <Fact label="Kind">
              <MonoValue>{value.kind}</MonoValue>
            </Fact>
            <Fact label="Revision">
              <MonoValue>{older ?? value.revision}</MonoValue>
            </Fact>
            {read ? (
              <Fact label="Feedback keys">
                <MonoValue>{read.feedback_keys?.join(", ") || MISSING}</MonoValue>
              </Fact>
            ) : null}
            {readAt ? (
              <Fact label="Updated">
                <TimeAgo value={readAt} now={now} />
              </Fact>
            ) : null}
          </dl>
          {older === undefined && value.description ? (
            <p className="wrap-anywhere">{value.description}</p>
          ) : null}
          <RevisionNav
            workspaceId={workspaceId}
            evaluatorId={evaluatorId}
            reading={older ?? value.revision}
            latest={value.revision}
          />
          {older === undefined ? (
            <DefinitionView exact={exact} credentials={credentials.data?.items} />
          ) : revision.data ? (
            <DefinitionView exact={revision.data} credentials={credentials.data?.items} />
          ) : revision.isError ? (
            <div className="-mx-5">
              <StateView kind="error" error={revision.error} onRetry={() => revision.refetch()} />
            </div>
          ) : (
            <div className="-mx-5">
              <StateView kind="loading" />
            </div>
          )}
          {definitionMissing ? (
            <Link
              to="/w/$workspaceId/evaluators/$evaluatorId"
              params={{ workspaceId, evaluatorId }}
              search={{}}
              className={STANDALONE_LINK}
            >
              Read the current revision
            </Link>
          ) : null}
          <RulesPanel workspaceId={workspaceId} evaluatorId={evaluatorId} />
        </div>
      )}
      {testing && value ? (
        <TestDialog
          workspaceId={workspaceId}
          target={{ evaluator_id: evaluatorId }}
          kind={value.kind}
          onClose={() => setTesting(false)}
        />
      ) : null}
      {deleting && value ? (
        <DeleteDialog
          workspaceId={workspaceId}
          evaluatorId={evaluatorId}
          name={value.name}
          onClose={() => setDeleting(false)}
        />
      ) : null}
    </>
  );
}
