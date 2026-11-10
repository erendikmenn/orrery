import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { useEffect, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { STANDALONE_LINK } from "../../design/button.tsx";
import { type DataColumn, DataTable, ROW_LINK } from "../../design/data-table.tsx";
import { MISSING } from "../../design/format.ts";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { evaluatorRulesKey } from "../evaluators/queries.ts";
import { emptyDraft } from "./draft.ts";
import {
  type Rule,
  type RuleWrite,
  rulesKey,
  useEvaluatorOptions,
  useRuleList,
} from "./queries.ts";
import { useRetryFocus } from "./retry-focus.ts";
import { RuleForm } from "./rule-form.tsx";

const GRID = "minmax(180px, 2fr) 90px 80px 50px 90px 100px";
const MIN_WIDTH = 660;
const FROM = "/w/$workspaceId/rules";

function columnsFor(workspaceId: string, now: number): DataColumn<Rule>[] {
  return [
    {
      id: "name",
      header: "Name",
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
      // A long rate does not fit the column: its tooltip holds it, section 2.6.
      cell: (row) => (
        <span title={String(row.sampling_rate)}>
          <MonoValue>{row.sampling_rate}</MonoValue>
        </span>
      ),
    },
    {
      id: "enabled",
      header: "On",
      cell: (row) => <span className="text-muted">{row.enabled ? "on" : "off"}</span>,
    },
    {
      id: "backfill",
      header: "Backfill",
      cell: (row) => <span className="text-muted">{row.backfill?.status ?? MISSING}</span>,
    },
    {
      id: "updated",
      header: "Updated",
      cell: (row) => (
        <span className="text-muted">
          <TimeAgo value={row.updated_at} now={now} />
        </span>
      ),
    },
  ];
}

const getRowId = (row: Rule) => row.id;

/** What an empty list leaves to do. A rule needs an evaluator before anything else. */
function NoRules({ workspaceId, onOpen }: { workspaceId: string; onOpen: () => void }) {
  const evaluators = useEvaluatorOptions(workspaceId);
  return (
    <StateView kind="empty" title="No rules yet">
      <p>A rule runs an evaluator on the runs of a project, dataset or experiment.</p>
      {evaluators.query.isSuccess && evaluators.options.length === 0 ? (
        <p>
          It needs an evaluator first.{" "}
          <Link
            to="/w/$workspaceId/evaluators/new"
            params={{ workspaceId }}
            className="text-ink underline"
          >
            New evaluator
          </Link>
          .
        </p>
      ) : (
        <Link
          to={FROM}
          params={{ workspaceId }}
          search={{ create: true }}
          onClick={onOpen}
          className={STANDALONE_LINK}
        >
          Create a rule from an evaluator
        </Link>
      )}
    </StateView>
  );
}

export function RulesPage() {
  const { workspaceId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate({ from: FROM });
  const queryClient = useQueryClient();
  const { rules, rows } = useRuleList(workspaceId);
  const [now] = useState(() => Date.now());
  const columns = useMemo(() => columnsFor(workspaceId, now), [workspaceId, now]);
  const hasRows = rows.length > 0;
  const creating = search.create === true;

  const newRuleLink = useRef<HTMLAnchorElement>(null);
  const nameField = useRef<HTMLInputElement>(null);
  const focusForm = useRef(false);
  const focusLink = useRef(false);
  const retrying = useRetryFocus(!rules.isFetching, () => newRuleLink.current);

  // The link that opens the form goes away, and so does the form: section 2.6.
  useEffect(() => {
    if (creating && focusForm.current) {
      focusForm.current = false;
      nameField.current?.focus();
    } else if (!creating && focusLink.current) {
      focusLink.current = false;
      newRuleLink.current?.focus();
    }
  }, [creating]);

  const create = useMutation({
    mutationFn: (body: RuleWrite) => inWorkspace(workspaceId).post("/evaluator-rules", { body }),
    onSuccess: (rule) => {
      void queryClient.invalidateQueries({ queryKey: rulesKey(workspaceId) });
      void queryClient.invalidateQueries({ queryKey: evaluatorRulesKey(workspaceId) });
      void navigate({
        to: "/w/$workspaceId/rules/$ruleId",
        params: { workspaceId, ruleId: rule.id },
      });
    },
  });

  // The mutation outlives the form, and a refusal must not reopen with the next one.
  const resetCreate = create.reset;
  useEffect(() => {
    if (!creating) {
      resetCreate();
    }
  }, [creating, resetCreate]);

  const initial = useMemo(
    () => emptyDraft(search.evaluator),
    // A new form per evaluator it was opened for.
    [search.evaluator],
  );
  const open = () => {
    focusForm.current = true;
  };

  if (creating) {
    return (
      <>
        <PageHeader title="New rule">
          <Link
            to={FROM}
            params={{ workspaceId }}
            search={{}}
            onClick={() => {
              focusLink.current = true;
            }}
            className={`${STANDALONE_LINK} ml-auto`}
          >
            All rules
          </Link>
        </PageHeader>
        <RuleForm
          key={search.evaluator ?? ""}
          workspaceId={workspaceId}
          initial={initial}
          save={create}
          saveLabel="Create rule"
          savingLabel="Creating ..."
          nameRef={nameField}
          onCancel={() => {
            focusLink.current = true;
            void navigate({ to: FROM, params: { workspaceId }, search: {} });
          }}
        />
      </>
    );
  }

  return (
    <>
      <PageHeader title="Rules" />
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 px-5 pt-3 text-muted">
        <output>
          {rules.isSuccess || hasRows ? (
            <>
              <MonoValue>{rows.length.toLocaleString("en-US")}</MonoValue> loaded
              {rules.hasNextPage ? ", more to load" : ""}
            </>
          ) : null}
        </output>
        <Link
          ref={newRuleLink}
          to={FROM}
          params={{ workspaceId }}
          search={{ create: true }}
          onClick={open}
          className={STANDALONE_LINK}
        >
          New rule
        </Link>
      </div>
      <LiveNote className="pt-2">
        {rules.isError && hasRows ? (
          <StaleNote
            error={rules.error}
            onRetry={retrying(() =>
              rules.isFetchNextPageError ? rules.fetchNextPage() : rules.refetch(),
            )}
          />
        ) : null}
      </LiveNote>
      {hasRows ? (
        <DataTable
          label="Rules"
          columns={columns}
          data={rows}
          getRowId={getRowId}
          template={GRID}
          minWidth={MIN_WIDTH}
          hasMore={rules.hasNextPage}
          loadingMore={rules.isFetchingNextPage}
          onLoadMore={rules.isFetchNextPageError ? undefined : rules.fetchNextPage}
        />
      ) : rules.isPending ? (
        <StateView kind="loading" />
      ) : rules.isError ? (
        <StateView kind="error" error={rules.error} onRetry={retrying(() => rules.refetch())} />
      ) : (
        <NoRules workspaceId={workspaceId} onOpen={open} />
      )}
    </>
  );
}
