import { useEffect, useRef, useState } from "react";

import { Button } from "../../design/button.tsx";
import { StateView } from "../../design/state-view.tsx";
import { FeedbackEntry, FeedbackForm } from "../feedback/feedback-form.tsx";
import { feedbackKey, useFeedbackConfigs, useTraceFeedback } from "./use-trace.ts";
import { verdictsOf } from "./verdict.ts";

type SectionProps = { workspaceId: string; traceId: string; runId: string };

/** The feedback on one step, with its add form. docs/ui.md section 7.4. */
export function FeedbackSection({ workspaceId, traceId, runId }: SectionProps) {
  const feedback = useTraceFeedback(workspaceId, traceId);
  // Read ahead, so the form opens with the fields its key's config decides.
  useFeedbackConfigs(workspaceId);
  const [adding, setAdding] = useState(false);
  const addButton = useRef<HTMLButtonElement>(null);
  const focusAddAfterForm = useRef(false);
  useEffect(() => {
    if (!adding && focusAddAfterForm.current) {
      addButton.current?.focus();
      focusAddAfterForm.current = false;
    }
  }, [adding]);
  const closeForm = () => {
    focusAddAfterForm.current = true;
    setAdding(false);
  };
  const all = feedback.data?.pages.flatMap((page) => page.items) ?? [];
  // The reader's verdict has its own place above.
  const verdictId = verdictsOf(all).get(runId)?.entry.id;
  const entries = all.filter((entry) => entry.run_id === runId && entry.id !== verdictId);

  return (
    <section className="flex flex-col gap-2">
      <h3 className="text-label font-medium text-muted">Feedback</h3>
      {feedback.isPending ? <span className="text-muted">Loading ...</span> : null}
      {feedback.isError ? (
        <StateView kind="error" error={feedback.error} onRetry={() => void feedback.refetch()} />
      ) : null}
      {feedback.isSuccess && entries.length === 0 ? (
        <span className="text-muted">
          {feedback.hasNextPage
            ? "None on this step in what has been read so far."
            : verdictId === undefined
              ? "No feedback on this step."
              : "No other feedback on this step."}
        </span>
      ) : null}
      {entries.length > 0 ? (
        <ul className="flex flex-col gap-3">
          {entries.map((entry) => (
            <li key={entry.id}>
              <FeedbackEntry
                workspaceId={workspaceId}
                entry={entry}
                listKey={feedbackKey(workspaceId, traceId)}
                readAt={feedback.dataUpdatedAt}
                onRemoved={() => addButton.current?.focus()}
              />
            </li>
          ))}
        </ul>
      ) : null}
      {feedback.hasNextPage ? (
        <div>
          <Button
            className="-ml-2.5"
            waiting={feedback.isFetchingNextPage}
            onClick={() => void feedback.fetchNextPage()}
          >
            {feedback.isFetchingNextPage ? "Loading ..." : "Load more feedback"}
          </Button>
        </div>
      ) : null}
      {adding ? (
        <FeedbackForm
          workspaceId={workspaceId}
          target={{ run_id: runId, trace_id: traceId }}
          listKey={feedbackKey(workspaceId, traceId)}
          onDone={closeForm}
        />
      ) : (
        <div>
          <Button ref={addButton} strong className="-ml-2.5" onClick={() => setAdding(true)}>
            Add feedback
          </Button>
        </div>
      )}
    </section>
  );
}
