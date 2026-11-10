import { useMutation, useQueryClient } from "@tanstack/react-query";
import { Link, useNavigate, useParams, useSearch } from "@tanstack/react-router";
import { useMemo } from "react";

import { inWorkspace } from "../../api/client.ts";
import { STANDALONE_LINK } from "../../design/button.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { emptyDraft } from "./draft.ts";
import { ExperimentForm } from "./experiment-form.tsx";
import { type ExperimentCreate, afterExperimentWrite } from "./queries.ts";

const FROM = "/w/$workspaceId/experiments/new";

export function NewExperimentPage() {
  const { workspaceId } = useParams({ from: FROM });
  const search = useSearch({ from: FROM });
  const navigate = useNavigate();
  const queryClient = useQueryClient();
  const initial = useMemo(() => emptyDraft(search.dataset), [search.dataset]);

  const create = useMutation({
    mutationFn: (body: ExperimentCreate) => inWorkspace(workspaceId).post("/experiments", { body }),
    onSuccess: (experiment) => {
      afterExperimentWrite(queryClient, workspaceId);
      void navigate({
        to: "/w/$workspaceId/experiments/$experimentId",
        params: { workspaceId, experimentId: experiment.id },
      });
    },
  });

  return (
    <>
      <PageHeader title="New experiment">
        <Link
          to="/w/$workspaceId/experiments"
          params={{ workspaceId }}
          search={{}}
          className={`${STANDALONE_LINK} ml-auto`}
        >
          All experiments
        </Link>
      </PageHeader>
      <ExperimentForm
        key={search.dataset ?? ""}
        workspaceId={workspaceId}
        initial={initial}
        save={create}
        onCancel={() =>
          void navigate({ to: "/w/$workspaceId/experiments", params: { workspaceId }, search: {} })
        }
      />
    </>
  );
}
