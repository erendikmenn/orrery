import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";
import { type FormEvent, type ReactNode, useEffect, useId, useMemo, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError, describeError } from "../../api/errors.ts";
import { exactMember } from "../../api/json-text.ts";
import { Button, STANDALONE_LINK } from "../../design/button.tsx";
import { ConfirmDialog, Dialog } from "../../design/dialog.tsx";
import { FormFailure, TextField, fieldError } from "../../design/field.tsx";
import { formatDuration, formatTokens } from "../../design/format.ts";
import { JsonBlock } from "../../design/json-block.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue, TimeAgo } from "../../design/values.tsx";
import { Fact } from "../datasets/fact.tsx";
import { LiveNote } from "../datasets/live-note.tsx";
import { evaluatorRulesKey, useEvaluator } from "../evaluators/queries.ts";
import { type RuleDraft, draftFromRule, isTargetKind } from "./draft.ts";
import {
  type Rule,
  type RuleBackfill,
  type RuleStats,
  type RuleWrite,
  ruleKey,
  rulesKey,
  useRule,
  useRuleStats,
  useTarget,
} from "./queries.ts";
import { firstControl, useRetryFocus } from "./retry-focus.ts";
import { RuleForm } from "./rule-form.tsx";

const FROM = "/w/$workspaceId/rules/$ruleId";

/** A timestamp in microseconds, the precision of the API, which Date alone would drop. */
function microseconds(timestamp: string): number {
  const fraction = /\.(\d+)/.exec(timestamp)?.[1] ?? "";
  return Date.parse(timestamp) * 1000 + Number(fraction.padEnd(6, "0").slice(3, 6));
}

/**
 * Whether the scheduler's last error is still the news. A scan records its error and its
 * tick at one instant, and a later good scan moves only the tick: so an error that the
 * tick has not passed is current.
 */
export function errorIsCurrent(stats: RuleStats): boolean {
  return (
    stats.last_error !== null &&
    stats.last_error_at !== null &&
    (stats.last_tick_at === null ||
      microseconds(stats.last_error_at) >= microseconds(stats.last_tick_at))
  );
}

/** The word for a backfill's state: done with a reason is not the whole range. */
function backfillWord(backfill: RuleBackfill): string {
  return backfill.status === "done" && backfill.stop_reason ? "stopped early" : backfill.status;
}

/** Why a backfill stopped short, in words: a reason the UI does not know reads as sent. */
const STOP_REASONS: Record<string, string> = {
  target_deleted: "its target was deleted",
};

/** What a target or evaluator read gives to its fact. */
type NameRead = {
  data?: { name: string };
  error: unknown;
  isFetching: boolean;
  refetch: () => unknown;
};

function NamedLink({
  query,
  id,
  children,
}: {
  query: NameRead;
  id: string;
  children: (name: string) => ReactNode;
}) {
  const box = useRef<HTMLDivElement>(null);
  const retrying = useRetryFocus(!query.isFetching, () => firstControl(box.current));
  if (query.data) {
    return (
      <div ref={box} tabIndex={-1}>
        {children(query.data.name)}
      </div>
    );
  }
  const gone = query.error instanceof ApiError && query.error.status === 404;
  return (
    <div ref={box} tabIndex={-1}>
      <MonoValue>{id}</MonoValue>
      {gone ? <span className="ml-1 font-medium text-accent">not found</span> : null}
      {query.error && !gone ? (
        <div className="-mx-5">
          <StateView kind="error" error={query.error} onRetry={retrying(() => query.refetch())} />
        </div>
      ) : null}
    </div>
  );
}

function TargetFact({ workspaceId, rule }: { workspaceId: string; rule: Rule }) {
  const target = useTarget(workspaceId, rule);
  const id = (rule.target_kind === "dataset" ? rule.dataset_id : rule.project_id) ?? "";
  return (
    <Fact label={`Target: ${rule.target_kind}`}>
      <NamedLink query={target} id={id}>
        {(name) =>
          rule.target_kind === "dataset" ? (
            <Link
              to="/w/$workspaceId/datasets/$datasetId"
              params={{ workspaceId, datasetId: id }}
              className={STANDALONE_LINK}
            >
              {name}
            </Link>
          ) : rule.target_kind === "experiment" ? (
            <Link
              to="/w/$workspaceId/experiments/$experimentId"
              params={{ workspaceId, experimentId: id }}
              className={STANDALONE_LINK}
            >
              {name}
            </Link>
          ) : (
            <Link
              to="/w/$workspaceId/p/$projectId/traces"
              params={{ workspaceId, projectId: id }}
              className={STANDALONE_LINK}
            >
              {name}
            </Link>
          )
        }
      </NamedLink>
    </Fact>
  );
}

function EvaluatorFact({ workspaceId, rule }: { workspaceId: string; rule: Rule }) {
  const evaluator = useEvaluator(workspaceId, rule.evaluator_id);
  return (
    <Fact label="Evaluator">
      <NamedLink
        query={{
          data: evaluator.data?.value,
          error: evaluator.error,
          isFetching: evaluator.isFetching,
          refetch: evaluator.refetch,
        }}
        id={rule.evaluator_id}
      >
        {(name) => (
          <Link
            to="/w/$workspaceId/evaluators/$evaluatorId"
            params={{ workspaceId, evaluatorId: rule.evaluator_id }}
            className={STANDALONE_LINK}
          >
            {name}
          </Link>
        )}
      </NamedLink>
    </Fact>
  );
}

const count = (value: number) => <MonoValue>{formatTokens(value)}</MonoValue>;

function ErrorBlock({ text, current }: { text: string; current: boolean }) {
  return (
    <p
      role={current ? "alert" : undefined}
      className={`rounded-md px-3 py-2.5 font-mono text-label wrap-anywhere ${current ? "bg-soft text-accent" : "bg-panel text-ink"}`}
    >
      {text}
    </p>
  );
}

function BackfillFacts({
  backfill,
  stats,
  now,
}: {
  backfill: RuleBackfill;
  stats?: RuleStats;
  now: number;
}) {
  const stopped = backfill.status === "done" && backfill.stop_reason ? backfill.stop_reason : null;
  return (
    <>
      {stopped === null ? null : (
        <p className="font-medium text-accent">
          The range was not fully scanned: {STOP_REASONS[stopped] ?? `stopped (${stopped})`}.
        </p>
      )}
      <dl className="flex flex-wrap gap-x-6 gap-y-3">
        <Fact label="State">
          <LiveNote>
            <span className="text-muted">{backfillWord(backfill)}</span>
          </LiveNote>
        </Fact>
        <Fact label="Runs scanned">{count(backfill.runs_scanned)}</Fact>
        <Fact label="Jobs enqueued">{count(backfill.jobs_enqueued)}</Fact>
        {stats && backfill.status === "running" ? (
          <Fact label="Backfill jobs queued">{count(stats.queued_backfill_jobs)}</Fact>
        ) : null}
        <Fact label="Range">
          <MonoValue>
            {backfill.start_time} to {backfill.end_time}
          </MonoValue>
        </Fact>
        <Fact label="Started">
          <TimeAgo value={backfill.started_at} now={now} />
        </Fact>
        <Fact label="Finished">
          <TimeAgo value={backfill.finished_at} now={now} />
        </Fact>
      </dl>
    </>
  );
}

function StatsPanel({
  workspaceId,
  ruleId,
  rule,
}: {
  workspaceId: string;
  ruleId: string;
  rule: Rule;
}) {
  const stats = useRuleStats(workspaceId, ruleId);
  const section = useRef<HTMLElement>(null);
  const retrying = useRetryFocus(!stats.isFetching, () => firstControl(section.current));
  const [opened] = useState(() => Date.now());
  // Polling moves these times on: a scheduler that has stopped must read older and older.
  const now = Math.max(opened, stats.dataUpdatedAt, stats.errorUpdatedAt);
  const data = stats.data;
  const backfill = data ? data.backfill : rule.backfill;
  return (
    <>
      <section ref={section} tabIndex={-1} aria-label="Keeping up" className="flex flex-col gap-2">
        <h2 className="text-label font-medium text-muted">Keeping up</h2>
        <LiveNote className="-mx-5">
          {stats.isError && data ? (
            <StaleNote error={stats.error} onRetry={retrying(() => stats.refetch())} />
          ) : null}
        </LiveNote>
        {data ? (
          <>
            <dl className="flex flex-wrap gap-x-6 gap-y-3">
              <Fact label="Queued">{count(data.jobs.queued)}</Fact>
              <Fact label="Running">{count(data.jobs.leased)}</Fact>
              <Fact label="Succeeded">{count(data.jobs.succeeded)}</Fact>
              <Fact label="Failed">{count(data.jobs.failed)}</Fact>
              <Fact label="Cancelled">{count(data.jobs.cancelled)}</Fact>
              <Fact label="Runs scanned">{count(data.runs_scanned)}</Fact>
              <Fact label="Jobs enqueued">{count(data.jobs_enqueued)}</Fact>
              <Fact label="Watermark lag">
                <MonoValue>{formatDuration(data.watermark_lag_ms)}</MonoValue>
              </Fact>
              <Fact label="Last scan">
                <TimeAgo value={data.last_tick_at} now={now} />
              </Fact>
            </dl>
            <p className="text-muted">
              Rules evaluate ended runs, so an open run is simply not evaluated yet.
            </p>
            <div>
              <Link
                to="/w/$workspaceId/settings/jobs"
                params={{ workspaceId }}
                // The Jobs screen reads this param; its route is typed once ui-admin's lands.
                search={{ rule_id: ruleId } as never}
                className={STANDALONE_LINK}
              >
                See this rule's jobs
              </Link>
            </div>
            {data.last_error ? (
              <div className="flex flex-col gap-1">
                <p className="text-label text-muted">
                  Last scan error <TimeAgo value={data.last_error_at} now={now} />
                  {errorIsCurrent(data) ? "" : ". Later scans have run since."}
                </p>
                <ErrorBlock
                  key={data.last_error_at}
                  text={data.last_error}
                  current={errorIsCurrent(data)}
                />
              </div>
            ) : null}
            <div className="flex flex-col gap-1">
              {data.last_job_error ? (
                <p className="text-label text-muted">
                  Last job error <TimeAgo value={data.last_job_error_at} now={now} />
                </p>
              ) : null}
              <LiveNote>
                {data.last_job_error ? (
                  <ErrorBlock text={data.last_job_error} current={false} />
                ) : null}
              </LiveNote>
            </div>
          </>
        ) : stats.isError ? (
          <div className="-mx-5">
            <StateView kind="error" error={stats.error} onRetry={retrying(() => stats.refetch())} />
          </div>
        ) : (
          <div className="-mx-5">
            <StateView kind="loading" />
          </div>
        )}
      </section>
      <section aria-label="Backfill" className="flex flex-col gap-2">
        <h2 className="text-label font-medium text-muted">Backfill</h2>
        {backfill ? (
          <BackfillFacts backfill={backfill} stats={data} now={now} />
        ) : (
          <p className="text-muted">
            {rule.target_kind === "experiment"
              ? "No backfill has run. This rule evaluates every run of its experiment, past and future."
              : "No backfill has run. A rule sees runs received from now on, and Backfill reaches past ones."}
          </p>
        )}
      </section>
    </>
  );
}

function BackfillDialog({
  workspaceId,
  ruleId,
  storedBackfill,
  onStarted,
  onClose,
}: {
  workspaceId: string;
  ruleId: string;
  /** The rule's own backfill, until the polled statistics have answered. */
  storedBackfill: RuleBackfill | null | undefined;
  onStarted: () => void;
  onClose: () => void;
}) {
  const queryClient = useQueryClient();
  const stats = useRuleStats(workspaceId, ruleId);
  const running = (stats.data ? stats.data.backfill : storedBackfill)?.status === "running";
  const [from, setFrom] = useState("");
  const [to, setTo] = useState("");
  const [fromMissing, setFromMissing] = useState(false);
  const [toUnfinished, setToUnfinished] = useState(false);
  const toField = useRef<HTMLInputElement>(null);
  const warning = useId();
  const start = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).post("/evaluator-rules/{rule_id}/backfill", {
        path: { rule_id: ruleId },
        body: {
          start_time: new Date(from).toISOString(),
          end_time: to === "" ? undefined : new Date(to).toISOString(),
        },
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ruleKey(workspaceId, ruleId) });
      void queryClient.invalidateQueries({ queryKey: rulesKey(workspaceId) });
      onStarted();
    },
  });

  const submit = (event?: FormEvent<HTMLFormElement>) => {
    event?.preventDefault();
    if (start.isPending) {
      return;
    }
    // A browser reports a date typed only in part as an empty value, which here means now.
    const unfinished = toField.current?.validity.badInput === true;
    setFromMissing(from === "");
    setToUnfinished(unfinished);
    if (from !== "" && !unfinished) {
      start.mutate();
    }
  };
  const canRetry = start.error !== null && describeError(start.error).canRetry;

  return (
    <Dialog
      title="Backfill"
      busy={start.isPending}
      describedBy={running ? warning : undefined}
      onClose={onClose}
    >
      <form onSubmit={submit} className="flex flex-col gap-3" noValidate>
        <p>
          Evaluates runs that started in this range, with the rule's filter and sampling. At most
          400 days, not ending in the future. A run the rule already evaluated is not evaluated
          again.
        </p>
        {running ? (
          <p id={warning} className="font-medium">
            A backfill is running. Starting this one replaces it.
          </p>
        ) : null}
        <TextField
          label="From"
          type="datetime-local"
          required
          value={from}
          error={
            fromMissing ? "Choose where the range starts." : fieldError(start.error, "start_time")
          }
          onChange={(event) => setFrom(event.target.value)}
        />
        <TextField
          ref={toField}
          label="To"
          type="datetime-local"
          value={to}
          error={
            toUnfinished
              ? "Finish this date, or empty it to end at now."
              : fieldError(start.error, "end_time")
          }
          onChange={(event) => setTo(event.target.value)}
        />
        <p className="text-muted">Leave To empty to end at now.</p>
        <FormFailure error={start.error} fields={["start_time", "end_time"]} />
        <div className="mt-1 flex flex-wrap justify-end gap-2">
          <Button aria-disabled={start.isPending} onClick={() => !start.isPending && onClose()}>
            Cancel
          </Button>
          <Button strong type="submit" aria-disabled={start.isPending}>
            {start.isPending ? "Starting ..." : canRetry ? "Try again" : "Start backfill"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

function DeleteDialog({
  workspaceId,
  ruleId,
  name,
  onClose,
}: {
  workspaceId: string;
  ruleId: string;
  name: string;
  onClose: () => void;
}) {
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const remove = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/evaluator-rules/{rule_id}", {
        path: { rule_id: ruleId },
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: rulesKey(workspaceId) });
      void queryClient.invalidateQueries({ queryKey: evaluatorRulesKey(workspaceId) });
      queryClient.removeQueries({ queryKey: ruleKey(workspaceId, ruleId) });
      void navigate({ to: "/w/$workspaceId/rules", params: { workspaceId }, search: {} });
    },
  });
  return (
    <ConfirmDialog
      title="Delete rule"
      confirmLabel="Delete rule"
      busyLabel="Deleting ..."
      busy={remove.isPending}
      error={remove.error}
      onConfirm={() => remove.mutate()}
      onClose={onClose}
    >
      <p>
        Delete <span className="font-medium">{name}</span>? Its queued jobs are cancelled. Jobs
        already running finish, and its jobs stay listed.
      </p>
    </ConfirmDialog>
  );
}

export function RulePage() {
  const { workspaceId, ruleId } = useParams({ from: FROM });
  const queryClient = useQueryClient();
  const rule = useRule(workspaceId, ruleId);
  const [editing, setEditing] = useState(false);
  const [backfilling, setBackfilling] = useState(false);
  const [deleting, setDeleting] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const editButton = useRef<HTMLButtonElement>(null);
  const nameField = useRef<HTMLInputElement>(null);
  const returnFocus = useRef(false);
  const allRules = useRef<HTMLAnchorElement>(null);
  const retrying = useRetryFocus(!rule.isFetching, () => allRules.current);

  const save = useMutation({
    mutationFn: (body: RuleWrite) =>
      inWorkspace(workspaceId).put("/evaluator-rules/{rule_id}", {
        path: { rule_id: ruleId },
        body,
      }),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ruleKey(workspaceId, ruleId) });
      void queryClient.invalidateQueries({ queryKey: rulesKey(workspaceId) });
      void queryClient.invalidateQueries({ queryKey: evaluatorRulesKey(workspaceId) });
      returnFocus.current = true;
      setEditing(false);
      setNotice("Saved.");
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

  const exact = rule.data;
  const value = exact?.value;
  const editable = value !== undefined && isTargetKind(value.target_kind);
  const draft: RuleDraft | null = useMemo(
    () => (exact && editing && editable ? draftFromRule(exact) : null),
    [exact, editing, editable],
  );
  const filterText = exact ? exactMember(exact, "filter") : null;

  return (
    <>
      <PageHeader title={value?.name ?? "Rule"}>
        <Link
          ref={allRules}
          to="/w/$workspaceId/rules"
          params={{ workspaceId }}
          search={{}}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          All rules
        </Link>
      </PageHeader>
      <LiveNote className="px-5 pt-2 text-ink">{notice}</LiveNote>
      <LiveNote className="pt-2">
        {rule.isError && exact ? (
          <StaleNote error={rule.error} onRetry={retrying(() => rule.refetch())} />
        ) : null}
      </LiveNote>
      {value === undefined ? (
        rule.isError ? (
          <StateView kind="error" error={rule.error} onRetry={retrying(() => rule.refetch())} />
        ) : (
          <StateView kind="loading" />
        )
      ) : draft ? (
        <RuleForm
          workspaceId={workspaceId}
          initial={draft}
          save={save}
          saveLabel="Save"
          savingLabel="Saving ..."
          saveNote="A new filter, sampling rate, grace period or evaluator applies to runs scanned from now on. A new target, and enabling a disabled rule, start scans at the present: runs received meanwhile are left to a backfill."
          nameRef={nameField}
          onCancel={() => {
            returnFocus.current = true;
            setEditing(false);
          }}
        />
      ) : (
        <div className="flex max-w-3xl flex-col gap-5 px-5 py-4">
          <div className="-ml-2.5 flex flex-wrap items-center gap-2">
            {editable ? (
              <Button
                ref={editButton}
                strong
                onClick={() => {
                  setNotice(null);
                  save.reset();
                  setEditing(true);
                }}
              >
                Edit
              </Button>
            ) : null}
            <Button onClick={() => setBackfilling(true)}>Backfill</Button>
            <Button onClick={() => setDeleting(true)}>Delete</Button>
          </div>
          <dl className="flex flex-wrap gap-x-6 gap-y-3">
            <TargetFact workspaceId={workspaceId} rule={value} />
            <EvaluatorFact workspaceId={workspaceId} rule={value} />
            <Fact label="Sampling rate">
              <MonoValue>{value.sampling_rate}</MonoValue>
            </Fact>
            <Fact label="Grace period">
              <MonoValue>{value.grace_seconds} s</MonoValue>
            </Fact>
            <Fact label="State">
              <span className="text-muted">{value.enabled ? "on" : "off"}</span>
            </Fact>
          </dl>
          {filterText === null ? (
            <p className="text-muted">No filter: this rule evaluates root runs only.</p>
          ) : (
            <JsonBlock label="Filter" text={filterText} />
          )}
          <StatsPanel workspaceId={workspaceId} ruleId={ruleId} rule={value} />
        </div>
      )}
      {backfilling ? (
        <BackfillDialog
          workspaceId={workspaceId}
          ruleId={ruleId}
          storedBackfill={value?.backfill}
          onStarted={() => {
            setBackfilling(false);
            setNotice("Backfill started.");
          }}
          onClose={() => setBackfilling(false)}
        />
      ) : null}
      {deleting && value ? (
        <DeleteDialog
          workspaceId={workspaceId}
          ruleId={ruleId}
          name={value.name}
          onClose={() => setDeleting(false)}
        />
      ) : null}
    </>
  );
}
