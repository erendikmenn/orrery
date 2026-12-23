import {
  Navigate,
  Outlet,
  type RouterHistory,
  createRootRoute,
  createRoute,
  createRouter,
  useParams,
} from "@tanstack/react-router";

import { DatasetPage } from "./features/datasets/dataset-page.tsx";
import { DatasetsPage } from "./features/datasets/datasets-page.tsx";
import { ExamplePage } from "./features/datasets/example-page.tsx";
import { parseDatasetSearch, parseDatasetsSearch } from "./features/datasets/search.ts";
import { EvaluatorPage } from "./features/evaluators/evaluator-page.tsx";
import { EvaluatorsPage } from "./features/evaluators/evaluators-page.tsx";
import { NewEvaluatorPage } from "./features/evaluators/new-evaluator-page.tsx";
import { parseEvaluatorSearch } from "./features/evaluators/search.ts";
import { ComparisonPage } from "./features/experiments/comparison-page.tsx";
import { ExperimentPage } from "./features/experiments/experiment-page.tsx";
import { ExperimentsPage } from "./features/experiments/experiments-page.tsx";
import { NewExperimentPage } from "./features/experiments/new-experiment-page.tsx";
import { parseComparisonSearch, parseExperimentsSearch } from "./features/experiments/search.ts";
import { FeedbackPage } from "./features/feedback/feedback-page.tsx";
import { parseFeedbackSearch } from "./features/feedback/search.ts";
import { ProjectsPage } from "./features/projects/projects-page.tsx";
import { parseProjectsSearch } from "./features/projects/use-projects.ts";
import { QueuePage } from "./features/queues/queue-page.tsx";
import { QueuesPage } from "./features/queues/queues-page.tsx";
import { ReviewPage } from "./features/queues/review-page.tsx";
import { parseQueueSearch, parseQueuesSearch } from "./features/queues/search.ts";
import { ReplayPage } from "./features/replay/replay-page.tsx";
import { RulePage } from "./features/rules/rule-page.tsx";
import { RulesPage } from "./features/rules/rules-page.tsx";
import { parseRulesSearch } from "./features/rules/search.ts";
import { ApiKeysPage } from "./features/settings/api-keys.tsx";
import { ProviderCredentialsPage } from "./features/settings/credentials.tsx";
import { FeedbackKeysPage } from "./features/settings/feedback-keys.tsx";
import { GeneralSettingsPage } from "./features/settings/general.tsx";
import { JobPage } from "./features/settings/job-page.tsx";
import { JobsPage } from "./features/settings/jobs.tsx";
import { parseJobsSearch } from "./features/settings/jobs-search.ts";
import { ModelPricesPage } from "./features/settings/prices.tsx";
import { ErrorPage, NotFoundPage } from "./features/shell/pages.tsx";
import { useRouteFocus } from "./features/shell/route-focus.ts";
import {
  HomePage,
  ProjectLayout,
  WorkspaceIndex,
  WorkspaceShell,
} from "./features/shell/shell.tsx";
import { SignInPage } from "./features/shell/sign-in.tsx";
import { parseStatsSearch } from "./features/stats/search.ts";
import { StatsPage } from "./features/stats/stats-page.tsx";
import { parseThreadsSearch } from "./features/threads/search.ts";
import { ThreadPage } from "./features/threads/thread-page.tsx";
import { ThreadsPage } from "./features/threads/threads-page.tsx";
import { TracePage } from "./features/trace/trace-page.tsx";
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

const projectsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "projects",
  validateSearch: parseProjectsSearch,
  component: ProjectsPage,
});

const projectRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "p/$projectId",
  component: ProjectLayout,
});

const tracesRoute = createRoute({
  getParentRoute: () => projectRoute,
  path: "traces",
  validateSearch: parseTracesSearch,
  component: TracesPage,
});

const threadsRoute = createRoute({
  getParentRoute: () => projectRoute,
  path: "threads",
  validateSearch: parseThreadsSearch,
  component: ThreadsPage,
});

const threadRoute = createRoute({
  getParentRoute: () => projectRoute,
  path: "threads/$threadId",
  component: ThreadPage,
});

const statsRoute = createRoute({
  getParentRoute: () => projectRoute,
  path: "stats",
  validateSearch: parseStatsSearch,
  component: StatsPage,
});

const feedbackRoute = createRoute({
  getParentRoute: () => projectRoute,
  path: "feedback",
  validateSearch: parseFeedbackSearch,
  component: FeedbackPage,
});

const traceRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "traces/$traceId",
  validateSearch: (search: Record<string, unknown>): { step?: string } =>
    typeof search.step === "string" ? { step: search.step } : {},
  component: TracePage,
});

const replayRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "traces/$traceId/replays/$replayId",
  validateSearch: (search: Record<string, unknown>): { run?: string } =>
    typeof search.run === "string" ? { run: search.run } : {},
  component: ReplayPage,
});

const datasetsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "datasets",
  validateSearch: parseDatasetsSearch,
  component: DatasetsPage,
});

const datasetRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "datasets/$datasetId",
  validateSearch: parseDatasetSearch,
  component: DatasetPage,
});

const exampleRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "datasets/$datasetId/examples/$exampleId",
  validateSearch: parseDatasetSearch,
  component: ExamplePage,
});

const evaluatorsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "evaluators",
  component: EvaluatorsPage,
});

const newEvaluatorRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "evaluators/new",
  component: NewEvaluatorPage,
});

const evaluatorRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "evaluators/$evaluatorId",
  validateSearch: parseEvaluatorSearch,
  component: EvaluatorPage,
});

const rulesRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "rules",
  validateSearch: parseRulesSearch,
  component: RulesPage,
});

const ruleRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "rules/$ruleId",
  component: RulePage,
});

const experimentsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "experiments",
  validateSearch: parseExperimentsSearch,
  component: ExperimentsPage,
});

const newExperimentRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "experiments/new",
  validateSearch: parseExperimentsSearch,
  component: NewExperimentPage,
});

const comparisonRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "experiments/compare",
  validateSearch: parseComparisonSearch,
  component: ComparisonPage,
});

const experimentRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "experiments/$experimentId",
  component: ExperimentPage,
});

const queuesRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "queues",
  validateSearch: parseQueuesSearch,
  component: QueuesPage,
});

const queueRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "queues/$queueId",
  validateSearch: parseQueueSearch,
  component: QueuePage,
});

const reviewRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "queues/$queueId/review",
  component: ReviewPage,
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

const settingsJobsRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "settings/jobs",
  validateSearch: parseJobsSearch,
  component: JobsPage,
});

const settingsJobRoute = createRoute({
  getParentRoute: () => workspaceRoute,
  path: "settings/jobs/$jobId",
  validateSearch: parseJobsSearch,
  component: JobPage,
});

const routeTree = rootRoute.addChildren([
  homeRoute,
  signInRoute,
  workspaceRoute.addChildren([
    workspaceIndexRoute,
    projectsRoute,
    projectRoute.addChildren([tracesRoute, threadsRoute, threadRoute, statsRoute, feedbackRoute]),
    traceRoute,
    replayRoute,
    datasetsRoute,
    datasetRoute,
    exampleRoute,
    evaluatorsRoute,
    newEvaluatorRoute,
    evaluatorRoute,
    rulesRoute,
    ruleRoute,
    experimentsRoute,
    newExperimentRoute,
    comparisonRoute,
    experimentRoute,
    queuesRoute,
    queueRoute,
    reviewRoute,
    settingsIndexRoute,
    settingsGeneralRoute,
    settingsApiKeysRoute,
    settingsCredentialsRoute,
    settingsFeedbackKeysRoute,
    settingsPricesRoute,
    settingsJobsRoute,
    settingsJobRoute,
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
