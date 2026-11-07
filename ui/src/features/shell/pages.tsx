import { type ErrorComponentProps, Link } from "@tanstack/react-router";
import { type ReactNode, useContext } from "react";

import { STANDALONE_LINK } from "../../design/button.tsx";
import { Logo } from "../../design/logo.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StateView } from "../../design/state-view.tsx";
import { InFrame } from "./in-frame.ts";

/** A route of docs/ui.md whose screen does not exist yet. */
export function NotBuiltPage({ title }: { title: string }) {
  return (
    <>
      <PageHeader title={title} />
      <StateView kind="empty" title="This screen is not built yet">
        Its plan is in docs/ui.md.
      </StateView>
    </>
  );
}

/** A page that can be reached with or without the frame around it. */
function OwnPage({ children }: { children: ReactNode }) {
  if (useContext(InFrame)) {
    return children;
  }
  return (
    <main className="flex min-h-dvh flex-col">
      <div className="px-5 pt-5">
        <Logo />
      </div>
      {children}
    </main>
  );
}

export function NotFoundPage() {
  return (
    <OwnPage>
      <PageHeader title="Not found" />
      <StateView kind="empty" title="There is nothing at this address">
        <Link to="/" className={STANDALONE_LINK}>
          Go to your workspace
        </Link>
      </StateView>
    </OwnPage>
  );
}

/** Where a page that crashed ends up. The frame around it stays. */
export function ErrorPage({ error, reset }: ErrorComponentProps) {
  return (
    <OwnPage>
      <PageHeader title="Error" />
      <StateView kind="error" error={error} onRetry={reset} />
    </OwnPage>
  );
}
