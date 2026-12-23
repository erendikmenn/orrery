import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { FIELD, Field } from "../../design/field.tsx";
import { newEntryId } from "../feedback/feedback-form.tsx";
import { answersKey } from "../traces/use-answers.ts";
import { feedbackKey, useTraceFeedback } from "./use-trace.ts";
import { VERDICT_KEY, type Verdict, verdictsOf } from "./verdict.ts";
import { Refusal, Sending } from "./write-state.tsx";

type FeedbackUpdate = components["schemas"]["FeedbackUpdate"];
export type Owner = { workspaceId: string; traceId: string; runId: string };

/** Writes and takes back what a person says of a step, in one entry that is kept up to date. */
export function useVerdictWrites(
  { workspaceId, traceId, runId }: Owner,
  verdict: Verdict | undefined,
) {
  const queryClient = useQueryClient();
  // One id for a first entry, so a second press before the list is read cannot add another.
  const [firstId, setFirstId] = useState(newEntryId);
  const onSettled = () =>
    Promise.all([
      queryClient.invalidateQueries({ queryKey: feedbackKey(workspaceId, traceId) }),
      // The lists of traces show it too. They are read again when next on screen.
      queryClient.invalidateQueries({
        queryKey: answersKey(workspaceId),
        refetchType: "none",
      }),
    ]);
  const say = useMutation({
    mutationFn: async (body: Required<Pick<FeedbackUpdate, "score">> & FeedbackUpdate) => {
      const api = inWorkspace(workspaceId);
      return verdict
        ? api.patch("/feedback/{feedback_id}", {
            path: { feedback_id: verdict.entry.id },
            body,
            contentType: "application/merge-patch+json",
          })
        : api.post("/feedback", {
            body: {
              id: firstId,
              run_id: runId,
              trace_id: traceId,
              key: VERDICT_KEY,
              source_type: "app",
              score: body.score,
              ...(body.comment ? { comment: body.comment } : {}),
              ...(body.correction ? { correction: body.correction } : {}),
            },
          });
    },
    onSettled,
  });
  const clear = useMutation({
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/feedback/{feedback_id}", {
        path: { feedback_id: verdict?.entry.id ?? "" },
      }),
    // A deleted entry's id is spent.
    onSuccess: () => setFirstId(newEntryId()),
    onSettled,
  });
  return { say, clear };
}

function WantedForm({
  verdict,
  pending,
  error,
  onSave,
  onCancel,
}: {
  verdict: Verdict | undefined;
  pending: boolean;
  error: unknown;
  onSave: (expected: string, why: string) => void;
  onCancel: () => void;
}) {
  const [expected, setExpected] = useState(verdict?.expected ?? "");
  const [why, setWhy] = useState(verdict?.why ?? "");
  const firstField = useRef<HTMLTextAreaElement>(null);
  useEffect(() => firstField.current?.focus(), []);
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (!pending) {
          onSave(expected.trim(), why.trim());
        }
      }}
      className="flex flex-col gap-3 rounded-md bg-bg p-3"
    >
      <Field label="What did you want instead?">
        <textarea
          ref={firstField}
          rows={4}
          value={expected}
          onChange={(event) => setExpected(event.target.value)}
          className={`${FIELD} h-auto resize-y py-2`}
        />
      </Field>
      <Field label="What went wrong? (optional)">
        <input
          value={why}
          onChange={(event) => setWhy(event.target.value)}
          autoComplete="off"
          className={FIELD}
        />
      </Field>
      {error ? <Refusal error={error} /> : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button strong type="submit" waiting={pending}>
          Save
        </Button>
        <Button waiting={pending} onClick={onCancel}>
          Not now
        </Button>
        <Sending pending={pending} />
      </div>
    </form>
  );
}

const CHOICE = "bg-panel aria-pressed:underline";

/**
 * Whether this is what the reader wanted, and what they wanted instead. One entry of
 * feedback under `correctness`, which is also what the API and LangSmith's tools read.
 * docs/ui.md section 7.4.
 */
export function VerdictSection({ isAnswer, ...owner }: Owner & { isAnswer: boolean }) {
  const feedback = useTraceFeedback(owner.workspaceId, owner.traceId);
  const entries = feedback.data?.pages.flatMap((page) => page.items) ?? [];
  const verdict = verdictsOf(entries).get(owner.runId);
  const { say, clear } = useVerdictWrites(owner, verdict);
  const [writing, setWriting] = useState(false);
  const noButton = useRef<HTMLButtonElement>(null);
  const yesButton = useRef<HTMLButtonElement>(null);
  const busy = say.isPending || clear.isPending || !feedback.isSuccess;
  // What was pressed shows at once; the list says so a moment later.
  const wanted = say.isPending ? Number(say.variables.score) === 1 : verdict?.wanted;
  const close = () => {
    setWriting(false);
    noButton.current?.focus();
  };

  return (
    <section
      aria-label="Your verdict"
      className={`flex flex-col gap-2 rounded-lg p-3 ${wanted === false ? "bg-soft" : "bg-side"}`}
    >
      <h3 className="font-medium">Is this the {isAnswer ? "answer" : "output"} you wanted?</h3>
      <div className="grid grid-cols-2 gap-2">
        <Button
          ref={yesButton}
          aria-pressed={wanted === true}
          waiting={busy}
          className={`${CHOICE} aria-pressed:text-mark`}
          onClick={() => {
            setWriting(false);
            say.mutate({ score: 1, correction: null, comment: null });
          }}
        >
          <span className="block text-center">Yes</span>
        </Button>
        <Button
          ref={noButton}
          aria-pressed={wanted === false}
          waiting={busy}
          className={`${CHOICE} aria-pressed:text-accent`}
          onClick={() => {
            setWriting(true);
            if (verdict?.wanted !== false) {
              say.mutate({ score: 0 });
            }
          }}
        >
          <span className="block text-center">No</span>
        </Button>
      </div>
      {writing ? (
        <WantedForm
          verdict={verdict}
          pending={say.isPending}
          error={say.error}
          onCancel={close}
          onSave={(expected, why) =>
            say.mutate(
              { score: 0, correction: expected || null, comment: why || null },
              { onSuccess: close },
            )
          }
        />
      ) : verdict ? (
        <>
          {verdict.expected ? (
            <div>
              <h4 className="text-label text-muted">You wanted</h4>
              <p className="wrap-anywhere whitespace-pre-wrap">{verdict.expected}</p>
            </div>
          ) : null}
          {verdict.why ? <p className="text-muted wrap-anywhere">{verdict.why}</p> : null}
          <div className="-ml-2.5 flex flex-wrap gap-1">
            {verdict.wanted ? null : (
              <Button strong waiting={busy} onClick={() => setWriting(true)}>
                {verdict.expected ? "Change it" : "Say what you wanted"}
              </Button>
            )}
            <Button
              waiting={busy}
              onClick={() => {
                yesButton.current?.focus();
                clear.mutate();
              }}
            >
              Clear
            </Button>
          </div>
        </>
      ) : null}
      {!writing && (say.error ?? clear.error) ? <Refusal error={say.error ?? clear.error} /> : null}
      {feedback.isError ? (
        <p className="text-muted">This waits until the feedback below can be read.</p>
      ) : null}
    </section>
  );
}
