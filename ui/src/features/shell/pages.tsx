import { type ErrorComponentProps, Link } from "@tanstack/react-router";

import { STANDALONE_LINK } from "../../design/button.tsx";
import { Logo } from "../../design/logo.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { StateView } from "../../design/state-view.tsx";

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

export function NotFoundPage() {
  return (
    <div className="flex flex-col gap-1 p-5">
      <Logo />
      <StateView kind="empty" title="There is nothing at this address">
        <Link to="/" className={STANDALONE_LINK}>
          Go to your workspace
        </Link>
      </StateView>
    </div>
  );
}

/** Where a page that crashed ends up. The frame around it stays. */
export function ErrorPage({ error, reset }: ErrorComponentProps) {
  return <StateView kind="error" error={error} onRetry={reset} />;
}
