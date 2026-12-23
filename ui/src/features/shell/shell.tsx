import { Link, Navigate, Outlet, useMatchRoute, useParams } from "@tanstack/react-router";
import { type ReactNode, useEffect, useState } from "react";

import { STANDALONE_LINK } from "../../design/button.tsx";
import { Logo } from "../../design/logo.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StateView } from "../../design/state-view.tsx";
import { InFrame } from "./in-frame.ts";
import { lastWorkspace, rememberProject, rememberWorkspace } from "./last-used.ts";
import { focusPage } from "./route-focus.ts";
import { type Project, type Workspace, useCurrentProject, useWorkspaces } from "./session.ts";
import { Switcher } from "./switcher.tsx";

const NAV_ITEM =
  "flex min-h-11 items-center rounded-md px-2.5 text-muted hover:bg-hover data-[status=active]:bg-sel data-[status=active]:font-medium data-[status=active]:text-mark";

function ProjectNav({
  workspaceId,
  project,
  onPicked,
}: {
  workspaceId: string;
  project: Project | null | undefined;
  onPicked: () => void;
}) {
  const matchRoute = useMatchRoute();
  // A trace's route has no project in it, so its link cannot match by itself.
  const onTrace = matchRoute({ to: "/w/$workspaceId/traces/$traceId", fuzzy: true }) !== false;
  if (!project) {
    return null;
  }
  const params = { workspaceId, projectId: project.id };
  return (
    <>
      <Link
        to="/w/$workspaceId/p/$projectId/traces"
        params={params}
        className={NAV_ITEM}
        onClick={onPicked}
        data-status={onTrace ? "active" : undefined}
        aria-current={onTrace ? "true" : undefined}
      >
        Traces
      </Link>
      <Link
        to="/w/$workspaceId/p/$projectId/threads"
        params={params}
        className={NAV_ITEM}
        onClick={onPicked}
      >
        Threads
      </Link>
      <Link
        to="/w/$workspaceId/p/$projectId/stats"
        params={params}
        className={NAV_ITEM}
        onClick={onPicked}
      >
        Stats
      </Link>
      <Link
        to="/w/$workspaceId/p/$projectId/feedback"
        params={params}
        className={NAV_ITEM}
        onClick={onPicked}
      >
        Feedback
      </Link>
    </>
  );
}

function WorkspaceNav({ workspaceId, onPicked }: { workspaceId: string; onPicked: () => void }) {
  const params = { workspaceId };
  return (
    <>
      <Link to="/w/$workspaceId/datasets" params={params} className={NAV_ITEM} onClick={onPicked}>
        Datasets
      </Link>
      <Link
        to="/w/$workspaceId/experiments"
        params={params}
        className={NAV_ITEM}
        onClick={onPicked}
      >
        Experiments
      </Link>
      <Link to="/w/$workspaceId/evaluators" params={params} className={NAV_ITEM} onClick={onPicked}>
        Evaluators
      </Link>
      <Link to="/w/$workspaceId/queues" params={params} className={NAV_ITEM} onClick={onPicked}>
        Review queues
      </Link>
      <Link to="/w/$workspaceId/settings" params={params} className={NAV_ITEM} onClick={onPicked}>
        Settings
      </Link>
    </>
  );
}

function Sidebar({ workspaces, workspace }: { workspaces: Workspace[]; workspace: Workspace }) {
  const [open, setOpen] = useState(false);
  const project = useCurrentProject(workspace.id);
  const close = () => setOpen(false);

  return (
    <nav
      aria-label="Main"
      className="flex max-h-dvh flex-none flex-col overflow-y-auto bg-side p-2.5 wide:flex-[1_1_200px] wide:px-2.5 wide:py-4"
    >
      <div className="flex min-h-11 items-center justify-between px-2.5 wide:min-h-0 wide:pt-1.5 wide:pb-4.5">
        <Logo />
        <button
          type="button"
          aria-expanded={open}
          aria-controls="main-nav"
          onClick={() => setOpen(!open)}
          className="min-h-11 rounded-md px-2.5 font-medium text-muted hover:bg-hover wide:hidden"
        >
          Menu
        </button>
      </div>
      <div
        id="main-nav"
        className={`${open ? "flex" : "hidden"} min-h-0 flex-1 flex-col gap-0.5 wide:flex`}
      >
        <ProjectNav workspaceId={workspace.id} project={project.data} onPicked={close} />
        <div className="h-3" />
        <WorkspaceNav workspaceId={workspace.id} onPicked={close} />
        <Switcher
          workspaces={workspaces}
          workspace={workspace}
          project={project.data}
          onPicked={close}
        />
      </div>
    </nav>
  );
}

function SkipLink() {
  return (
    <a
      href="#main"
      onClick={(event) => {
        event.preventDefault();
        focusPage();
      }}
      className="absolute top-2 left-2 z-20 flex min-h-11 items-center rounded-md bg-panel px-3 font-medium text-ink not-focus:sr-only"
    >
      Skip to content
    </a>
  );
}

function Frame({ sidebar, children }: { sidebar?: ReactNode; children: ReactNode }) {
  return (
    <div className="flex h-dvh flex-col overflow-hidden wide:flex-row">
      {sidebar ? <SkipLink /> : null}
      {sidebar}
      <main
        id="main"
        tabIndex={-1}
        className="flex min-h-0 min-w-0 flex-1 flex-col overflow-y-auto wide:flex-[999_1_560px]"
      >
        <InFrame value>{children}</InFrame>
      </main>
    </div>
  );
}

/** What every page under /w/$workspaceId sits in. */
export function WorkspaceShell() {
  const { workspaceId } = useParams({ from: "/w/$workspaceId" });
  const workspaces = useWorkspaces();
  const workspace = workspaces.data?.items.find((item) => item.id === workspaceId);

  useEffect(() => {
    if (workspace) {
      rememberWorkspace(workspace.id);
    }
  }, [workspace]);

  if (workspaces.isPending) {
    return (
      <Frame>
        <StateView kind="loading" />
      </Frame>
    );
  }
  // Only a first read: when a later one fails the data on screen stays. Section 6.
  if (workspaces.isLoadingError) {
    return (
      <Frame>
        <StateView kind="error" error={workspaces.error} onRetry={() => workspaces.refetch()} />
      </Frame>
    );
  }
  if (!workspace) {
    return (
      <Frame>
        <PageHeader title="Not found" />
        <StateView kind="empty" title="There is no such workspace here">
          <Link to="/" className={STANDALONE_LINK}>
            Go to your workspace
          </Link>
        </StateView>
      </Frame>
    );
  }
  return (
    <Frame sidebar={<Sidebar workspaces={workspaces.data.items} workspace={workspace} />}>
      <Outlet />
    </Frame>
  );
}

/** `/w/$workspaceId` opens the current project. */
export function WorkspaceIndex() {
  const { workspaceId } = useParams({ from: "/w/$workspaceId/" });
  const project = useCurrentProject(workspaceId);

  if (project.isPending) {
    return <StateView kind="loading" />;
  }
  if (project.isError) {
    return <StateView kind="error" error={project.error} onRetry={() => project.refetch()} />;
  }
  if (project.data === null) {
    return (
      <>
        <PageHeader title="No project" />
        <StateView kind="empty" title="This workspace has no project">
          <Link to="/w/$workspaceId/projects" params={{ workspaceId }} className={STANDALONE_LINK}>
            See its projects
          </Link>
        </StateView>
      </>
    );
  }
  return (
    <Navigate
      to="/w/$workspaceId/p/$projectId/traces"
      params={{ workspaceId, projectId: project.data.id }}
      replace
    />
  );
}

/** Pages of one project remember it as the last one used. */
export function ProjectLayout() {
  const { workspaceId, projectId } = useParams({ from: "/w/$workspaceId/p/$projectId" });
  useEffect(() => {
    rememberProject(workspaceId, projectId);
  }, [workspaceId, projectId]);
  return <Outlet />;
}

/** `/` opens the last workspace used here, else the first one. */
export function HomePage() {
  const workspaces = useWorkspaces();

  if (workspaces.isPending) {
    return (
      <Frame>
        <StateView kind="loading" />
      </Frame>
    );
  }
  if (workspaces.isError) {
    return (
      <Frame>
        <StateView kind="error" error={workspaces.error} onRetry={() => workspaces.refetch()} />
      </Frame>
    );
  }
  const items = workspaces.data.items;
  const remembered = items.find((item) => item.id === lastWorkspace());
  const workspace = remembered ?? items[0];
  if (!workspace) {
    return (
      <Frame>
        <PageHeader title="No workspace" />
        <StateView kind="empty" title="There is no workspace yet">
          Create one with orrery admin create-workspace.
        </StateView>
      </Frame>
    );
  }
  return <Navigate to="/w/$workspaceId" params={{ workspaceId: workspace.id }} replace />;
}
