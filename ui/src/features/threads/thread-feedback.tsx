import { useEffect, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { MISSING } from "../../design/format.ts";
import { StaleNote, StateView } from "../../design/state-view.tsx";
import { MonoValue } from "../../design/values.tsx";
import { FeedbackFacts, FeedbackForm } from "../feedback/feedback-form.tsx";
import { ActionForm, REVIEW_QUEUES } from "../trace/step-actions.tsx";
import { useFeedbackConfigs } from "../trace/use-trace.ts";
import { threadFeedbackKey, threadKey, useThreadFeedback } from "./use-thread.ts";

type FeedbackStats = components["schemas"]["FeedbackStats"];
type ThreadRef = { workspaceId: string; projectId: string; threadId: string };

/** The summary's feedback, on the thread and its turns alike, per key. */
function Scores({ stats }: { stats: FeedbackStats | undefined }) {
  const entries = Object.entries(stats ?? {});
  if (entries.length === 0) {
    return null;
  }
  return (
    <div className="flex flex-col gap-1">
      <h3 className="text-label font-medium text-muted">On this thread and its turns</h3>
      <ul className="flex flex-wrap gap-x-4 gap-y-1">
        {entries.map(([key, value]) => (
          <li key={key} className="wrap-anywhere">
            {key} <MonoValue>{value.avg == null ? MISSING : value.avg.toFixed(2)}</MonoValue>{" "}
            <span className="text-muted">({value.n.toLocaleString("en-US")})</span>
          </li>
        ))}
      </ul>
    </div>
  );
}

/** Thread feedback: read and added here. docs/ui.md section 7.5 has no edit or delete. */
export function ThreadFeedback({
  workspaceId,
  projectId,
  threadId,
  stats,
}: ThreadRef & { stats: FeedbackStats | undefined }) {
  const feedback = useThreadFeedback(workspaceId, projectId, threadId);
  // Read ahead, so the form opens with the fields its key's config decides.
  useFeedbackConfigs(workspaceId);
  const [adding, setAdding] = useState(false);
  const addButton = useRef<HTMLButtonElement>(null);
  const handBack = useRef(false);
  const { hasNextPage, isFetchingNextPage, isFetchNextPageError } = feedback;
  // The form and Load more go away, and the keyboard's place must not go with them.
  useEffect(() => {
    if (!adding && handBack.current) {
      addButton.current?.focus();
      handBack.current = false;
    }
  }, [adding]);
  const loading = useRef(false);
  useEffect(() => {
    if (loading.current && !hasNextPage && !isFetchingNextPage) {
      // Only the button that went away gives up the keyboard, not wherever it has moved on to.
      if (document.activeElement === document.body) {
        addButton.current?.focus();
      }
      loading.current = false;
    }
  }, [hasNextPage, isFetchingNextPage]);
  const closeForm = () => {
    handBack.current = true;
    setAdding(false);
  };

  const entries = feedback.data?.pages.flatMap((page) => page.items) ?? [];

  return (
    <section aria-label="Feedback" className="flex flex-col gap-2 px-5">
      <h2 className="text-label font-medium text-muted">Feedback</h2>
      <Scores stats={stats} />
      {/* Always there, section 2.6: a page adds entries above a button that keeps the focus. */}
      <output className="text-muted empty:-mt-2">
        {entries.length > 0 ? (
          <>
            <MonoValue>{entries.length.toLocaleString("en-US")}</MonoValue>{" "}
            {entries.length === 1 ? "entry" : "entries"} loaded
            {hasNextPage ? ", more to load" : ""}
          </>
        ) : null}
      </output>
      {feedback.isPending ? <span className="text-muted">Loading ...</span> : null}
      {feedback.isError && entries.length > 0 ? (
        <div className="-mx-5">
          <StaleNote
            error={feedback.error}
            onRetry={() =>
              void (isFetchNextPageError ? feedback.fetchNextPage() : feedback.refetch())
            }
            focusAfter={() => addButton.current}
          />
        </div>
      ) : null}
      {feedback.isError && entries.length === 0 ? (
        <StateView
          kind="error"
          error={feedback.error}
          onRetry={() => void feedback.refetch()}
          focusAfter={() => addButton.current}
        />
      ) : null}
      {feedback.isSuccess && entries.length === 0 ? (
        <span className="text-muted">No feedback on this thread yet.</span>
      ) : null}
      {entries.length > 0 ? (
        <ul className="flex flex-col gap-3">
          {entries.map((entry) => (
            <li key={entry.id} className="flex flex-col gap-1">
              <FeedbackFacts
                entry={entry}
                readAt={feedback.dataUpdatedAt}
                workspaceId={workspaceId}
              />
            </li>
          ))}
        </ul>
      ) : null}
      {hasNextPage ? (
        <div>
          <Button
            className="-ml-2.5"
            waiting={isFetchingNextPage}
            onClick={() => {
              loading.current = true;
              void feedback.fetchNextPage();
            }}
          >
            {isFetchingNextPage ? "Loading ..." : "Load more feedback"}
          </Button>
        </div>
      ) : null}
      {adding ? (
        <FeedbackForm
          workspaceId={workspaceId}
          target={{ project_id: projectId, thread_id: threadId }}
          listKey={threadFeedbackKey(workspaceId, projectId, threadId)}
          statsKey={threadKey(workspaceId, projectId, threadId)}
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

/** Puts this thread in a review queue. */
export function ThreadActions({ workspaceId, projectId, threadId }: ThreadRef) {
  const [open, setOpen] = useState(false);
  const [added, setAdded] = useState<string | null>(null);
  const button = useRef<HTMLButtonElement>(null);
  const handBack = useRef(false);

  // The form goes away, so the keyboard returns to the button that opened it.
  useEffect(() => {
    if (!open && handBack.current) {
      button.current?.focus();
      handBack.current = false;
    }
  }, [open]);

  const finish = (name: string) => {
    handBack.current = true;
    setOpen(false);
    setAdded(name === "" ? null : name);
  };

  return (
    <section aria-label="Actions" className="flex flex-col gap-2 px-5 pb-6">
      <h2 className="text-label font-medium text-muted">Actions</h2>
      {open ? (
        <ActionForm
          choice={REVIEW_QUEUES}
          workspaceId={workspaceId}
          send={(queueId) =>
            inWorkspace(workspaceId).post("/annotation-queues/{queue_id}/items", {
              path: { queue_id: queueId },
              body: {
                items: [{ target_kind: "thread", project_id: projectId, thread_id: threadId }],
              },
            })
          }
          onDone={finish}
        />
      ) : (
        <div className="-ml-2.5">
          <Button
            ref={button}
            onClick={() => {
              setAdded(null);
              setOpen(true);
            }}
          >
            Add to review queue
          </Button>
        </div>
      )}
      <output className="text-muted">{added ? `Added to ${added}.` : null}</output>
    </section>
  );
}
