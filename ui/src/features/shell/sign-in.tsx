import { useQueryClient } from "@tanstack/react-query";
import { useRouter, useSearch } from "@tanstack/react-router";
import { type FormEvent, useEffect, useState } from "react";

import { storeApiKey } from "../../api/auth.ts";
import { unscoped } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import { Logo } from "../../design/logo.tsx";
import { useDocumentTitle } from "../../design/page-header.tsx";
import { StateView } from "../../design/state-view.tsx";
import { resetSession, useWorkspaces, workspacesQuery } from "./session.ts";

/** Only a path of this app: never another origin, and never back here. */
export function safeRedirect(path: string | undefined): string {
  if (path === undefined || !/^\/(?!\/)/.test(path) || path.includes("\\")) {
    return "/";
  }
  return path.startsWith("/sign-in") ? "/" : path;
}

export function SignInPage() {
  const { redirect } = useSearch({ from: "/sign-in" });
  const router = useRouter();
  const queryClient = useQueryClient();
  const workspaces = useWorkspaces();
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<unknown>(null);
  const target = safeRedirect(redirect);
  useDocumentTitle("Sign in");

  // In local mode no key is needed, so there is nothing to do here.
  useEffect(() => {
    if (workspaces.isSuccess) {
      router.history.replace(target);
    }
  }, [workspaces.isSuccess, router, target]);

  const signIn = async (event: FormEvent) => {
    event.preventDefault();
    setBusy(true);
    setFailure(null);
    try {
      const page = await unscoped(key.trim()).get("/workspaces");
      storeApiKey(key.trim());
      setKey("");
      resetSession(queryClient);
      queryClient.setQueryData(workspacesQuery().queryKey, page);
    } catch (error) {
      setFailure(error);
    } finally {
      setBusy(false);
    }
  };

  const refused = failure instanceof ApiError && failure.status === 401;
  const unreachable =
    workspaces.isError &&
    !(workspaces.error instanceof ApiError && workspaces.error.status === 401);

  return (
    <main className="mx-auto flex min-h-dvh max-w-sm flex-col justify-center gap-4 p-5">
      <Logo />
      <h1 tabIndex={-1} className="text-title font-semibold">
        Sign in
      </h1>
      {unreachable ? (
        <StateView kind="error" error={workspaces.error} onRetry={() => workspaces.refetch()} />
      ) : null}
      <form onSubmit={signIn} className="flex flex-col gap-3">
        <label className="flex flex-col gap-1 text-label text-muted">
          API key
          <input
            type="password"
            autoComplete="off"
            required
            value={key}
            onChange={(event) => setKey(event.target.value)}
            aria-invalid={refused}
            aria-describedby={refused ? "sign-in-error" : undefined}
            className="h-11 rounded-md border border-muted bg-panel px-3 font-mono text-label text-ink"
          />
        </label>
        {refused ? (
          <p id="sign-in-error" role="alert" className="font-medium text-accent">
            That key was refused.
          </p>
        ) : null}
        {failure !== null && !refused ? <StateView kind="error" error={failure} /> : null}
        <p className="text-muted">
          The key stays in this tab only, and is gone when the tab closes.
        </p>
        <button
          type="submit"
          disabled={busy}
          className="min-h-11 rounded-md bg-sel px-3 font-medium hover:bg-hover"
        >
          Sign in
        </button>
      </form>
    </main>
  );
}
