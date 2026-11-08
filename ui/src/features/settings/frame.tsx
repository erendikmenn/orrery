import { Link, useParams } from "@tanstack/react-router";
import type { ReactNode } from "react";

import { PageHeader } from "../../design/page-header.tsx";
import { StateView } from "../../design/state-view.tsx";

const TAB =
  "flex min-h-11 items-center rounded-md px-2.5 text-muted hover:bg-hover data-[status=active]:bg-sel data-[status=active]:font-medium data-[status=active]:text-ink";

const TABS = [
  { to: "/w/$workspaceId/settings/general", label: "General" },
  { to: "/w/$workspaceId/settings/api-keys", label: "API keys" },
  { to: "/w/$workspaceId/settings/credentials", label: "Provider credentials" },
  { to: "/w/$workspaceId/settings/feedback-keys", label: "Feedback keys" },
  { to: "/w/$workspaceId/settings/prices", label: "Model prices" },
  { to: "/w/$workspaceId/settings/jobs", label: "Jobs" },
] as const;

function SettingsTabs() {
  const { workspaceId } = useParams({ from: "/w/$workspaceId" });
  return (
    <nav aria-label="Settings sections" className="flex flex-wrap gap-1 px-5 pt-2">
      {TABS.map(({ to, label }) => (
        <Link key={label} to={to} params={{ workspaceId }} className={TAB}>
          {label}
        </Link>
      ))}
    </nav>
  );
}

/** The header and tabs of every page of docs/ui.md section 7.8. */
export function SettingsFrame({ title, children }: { title: string; children: ReactNode }) {
  return (
    <>
      <PageHeader title={title} />
      <SettingsTabs />
      {children}
    </>
  );
}

/** A tab of section 7.8 whose screen is still to come. */
export function NotBuiltSettingsPage({ title }: { title: string }) {
  return (
    <SettingsFrame title={title}>
      <StateView kind="empty" title="This screen is not built yet">
        Its plan is in docs/ui.md.
      </StateView>
    </SettingsFrame>
  );
}
