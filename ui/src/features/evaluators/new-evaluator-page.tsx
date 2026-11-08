import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams } from "@tanstack/react-router";

import { inWorkspace } from "../../api/client.ts";
import { STANDALONE_LINK } from "../../design/button.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { emptyDraft } from "./draft.ts";
import { EvaluatorForm } from "./evaluator-form.tsx";
import { type EvaluatorWrite, evaluatorsKey } from "./queries.ts";

const FROM = "/w/$workspaceId/evaluators/new";

export function NewEvaluatorPage() {
  const { workspaceId } = useParams({ from: FROM });
  const navigate = useNavigate();
  const queryClient = useQueryClient();

  const create = useMutation({
    mutationFn: (body: EvaluatorWrite) => inWorkspace(workspaceId).post("/evaluators", { body }),
    onSuccess: (evaluator) => {
      void queryClient.invalidateQueries({ queryKey: evaluatorsKey(workspaceId) });
      void navigate({
        to: "/w/$workspaceId/evaluators/$evaluatorId",
        params: { workspaceId, evaluatorId: evaluator.id },
      });
    },
  });

  return (
    <>
      <PageHeader title="New evaluator">
        <Link
          to="/w/$workspaceId/evaluators"
          params={{ workspaceId }}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          All evaluators
        </Link>
      </PageHeader>
      <EvaluatorForm
        workspaceId={workspaceId}
        initial={emptyDraft()}
        lockedKind={false}
        save={create}
        saveLabel="Create evaluator"
        savingLabel="Creating ..."
        onCancel={() =>
          void navigate({ to: "/w/$workspaceId/evaluators", params: { workspaceId } })
        }
      />
    </>
  );
}
