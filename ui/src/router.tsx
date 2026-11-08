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

import { ApiKeysPage } from "./features/settings/api-keys.tsx";
import { ProviderCredentialsPage } from "./features/settings/credentials.tsx";
import { FeedbackKeysPage } from "./features/settings/feedback-keys.tsx";
import { NotBuiltSettingsPage } from "./features/settings/frame.tsx";
import { GeneralSettingsPage } from "./features/settings/general.tsx";
import { ModelPricesPage } from "./features/settings/prices.tsx";
import { ErrorPage, NotBuiltPage, NotFoundPage } from "./features/shell/pages.tsx";
import { useRouteFocus } from "./features/shell/route-focus.ts";
import {
  HomePage,
  ProjectLayout,
  WorkspaceIndex,
  WorkspaceShell,
} from "./features/shell/shell.tsx";
import { SignInPage } from "./features/shell/sign-in.tsx";
import { parseTracesSearch } from "./features/traces/search.ts";
import { TracesPage } from "./features/traces/traces-page.tsx";

function Root() {
  useRouteFocus();
  return <Outlet />;
}

const rootRoute = createRootRoute({ component: Root });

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

const tracesRoute = createRoute({
  getParentRoute: () => projectRoute,
  path: "traces",
  validateSearch: parseTracesSearch,
  component: TracesPage,
});

const traceRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "traces/$traceId",
  validateSearch: (search: Record<string, unknown>): { step?: string } =>
    typeof search.step === "string" ? { step: search.step } : {},
  component: () => <NotBuiltPage title="Trace" />,
});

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

const settingsApiKeysRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "settings/api-keys",
  component: ApiKeysPage,
});

const settingsCredentialsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "settings/credentials",
  component: ProviderCredentialsPage,
});

const settingsFeedbackKeysRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "settings/feedback-keys",
  component: FeedbackKeysPage,
});

const settingsPricesRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "settings/prices",
  component: ModelPricesPage,
});

/** A tab of section 7.8 whose screen is still to come, with the tabs around it. */
function settingsNotBuilt<const Path extends string>(path: Path, title: string) {
  return createRoute({
    getParentRoute: () => workspaceRoute,
    path,
    component: () => <NotBuiltSettingsPage title={title} />,
  });
}

const routeTree = rootRoute.addChildren([
  homeRoute,
  signInRoute,
  workspaceRoute.addChildren([
    workspaceIndexRoute,
    notBuilt(workspaceRoute, "projects", "Projects"),
    projectRoute.addChildren([
      tracesRoute,
      notBuilt(projectRoute, "threads", "Threads"),
      notBuilt(projectRoute, "threads/$threadId", "Thread"),
      notBuilt(projectRoute, "stats", "Stats"),
      notBuilt(projectRoute, "feedback", "Feedback"),
    ]),
    traceRoute,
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
    settingsApiKeysRoute,
    settingsCredentialsRoute,
    settingsFeedbackKeysRoute,
    settingsPricesRoute,
    settingsNotBuilt("settings/jobs", "Jobs"),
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
