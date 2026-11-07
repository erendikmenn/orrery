import {
  type AnyRoute,
  Navigate,
  Outlet,
  type RouterHistory,
  createRootRoute,
  createRoute,
  createRouter,
  useParams,
} from "@tanstack/react-router";

import { GeneralSettingsPage } from "./features/settings/general.tsx";
import { ErrorPage, NotBuiltPage, NotFoundPage } from "./features/shell/pages.tsx";
import {
  HomePage,
  ProjectLayout,
  WorkspaceIndex,
  WorkspaceShell,
} from "./features/shell/shell.tsx";
import { SignInPage } from "./features/shell/sign-in.tsx";

const rootRoute = createRootRoute({ component: Outlet });

const homeRoute = createRoute({ getParentRoute: () => rootRoute, path: "/", component: HomePage });

const signInRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/sign-in",
  validateSearch: (search: Record<string, unknown>): { redirect?: string } =>
    typeof search.redirect === "string" ? { redirect: search.redirect } : {},
  component: SignInPage,
});

const workspaceRoute = createRoute({
  getParentRoute: () => rootRoute,
  path: "/w/$workspaceId",
  component: WorkspaceShell,
});

const workspaceIndexRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "/",
  component: WorkspaceIndex,
});

const projectRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "p/$projectId",
  component: ProjectLayout,
});

/** A route of docs/ui.md whose screen is still to come. */
function notBuilt<Parent extends AnyRoute, const Path extends string>(
  parent: Parent,
  path: Path,
  title: string,
) {
  return createRoute({
    getParentRoute: () => parent,
    path,
    component: () => <NotBuiltPage title={title} />,
  });
}

const settingsIndexRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "settings",
  component: function SettingsIndex() {
    const { workspaceId } = useParams({ from: "/w/$workspaceId/settings" });
    return <Navigate to="/w/$workspaceId/settings/general" params={{ workspaceId }} replace />;
  },
});

const settingsGeneralRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "settings/general",
  component: GeneralSettingsPage,
});

const routeTree = rootRoute.addChildren([
  homeRoute,
  signInRoute,
  workspaceRoute.addChildren([
    workspaceIndexRoute,
    notBuilt(workspaceRoute, "projects", "Projects"),
    projectRoute.addChildren([
      notBuilt(projectRoute, "traces", "Traces"),
      notBuilt(projectRoute, "threads", "Threads"),
      notBuilt(projectRoute, "threads/$threadId", "Thread"),
      notBuilt(projectRoute, "stats", "Stats"),
      notBuilt(projectRoute, "feedback", "Feedback"),
    ]),
    notBuilt(workspaceRoute, "traces/$traceId", "Trace"),
    notBuilt(workspaceRoute, "datasets", "Datasets"),
    notBuilt(workspaceRoute, "datasets/$datasetId", "Dataset"),
    notBuilt(workspaceRoute, "datasets/$datasetId/examples/$exampleId", "Example"),
    notBuilt(workspaceRoute, "evaluators", "Evaluators"),
    notBuilt(workspaceRoute, "evaluators/new", "New evaluator"),
    notBuilt(workspaceRoute, "evaluators/$evaluatorId", "Evaluator"),
    notBuilt(workspaceRoute, "rules", "Rules"),
    notBuilt(workspaceRoute, "rules/$ruleId", "Rule"),
    notBuilt(workspaceRoute, "experiments", "Experiments"),
    notBuilt(workspaceRoute, "experiments/new", "New experiment"),
    notBuilt(workspaceRoute, "experiments/compare", "Comparison"),
    notBuilt(workspaceRoute, "experiments/$experimentId", "Experiment"),
    notBuilt(workspaceRoute, "queues", "Review queues"),
    notBuilt(workspaceRoute, "queues/$queueId", "Review queue"),
    notBuilt(workspaceRoute, "queues/$queueId/review", "Review"),
    settingsIndexRoute,
    settingsGeneralRoute,
    notBuilt(workspaceRoute, "settings/api-keys", "API keys"),
    notBuilt(workspaceRoute, "settings/credentials", "Provider credentials"),
    notBuilt(workspaceRoute, "settings/feedback-keys", "Feedback keys"),
    notBuilt(workspaceRoute, "settings/prices", "Model prices"),
    notBuilt(workspaceRoute, "settings/jobs", "Jobs"),
    notBuilt(workspaceRoute, "settings/jobs/$jobId", "Job"),
  ]),
]);

export function createAppRouter(options: { history?: RouterHistory } = {}) {
  return createRouter({
    routeTree,
    history: options.history,
    defaultNotFoundComponent: NotFoundPage,
    defaultErrorComponent: ErrorPage,
  });
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof createAppRouter>;
  }
}
