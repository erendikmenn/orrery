import { useQueryClient } from "@tanstack/react-query";
import { useNavigate } from "@tanstack/react-router";

import { clearApiKey, storedApiKey } from "../../api/auth.ts";
import { Button } from "../../design/button.tsx";
import { PageHeader } from "../../design/page-header.tsx";
import { ThemeControl } from "../../design/theme-control.tsx";
import { resetSession } from "../shell/session.ts";

/** The theme choice and signing out. The rest of docs/ui.md section 7.8 is not built yet. */
export function GeneralSettingsPage() {
  const navigate = useNavigate();
  const queryClient = useQueryClient();

  const signOut = () => {
    clearApiKey();
    resetSession(queryClient);
    void navigate({ to: "/sign-in" });
  };

  return (
    <>
      <PageHeader title="Settings" />
      <div className="flex flex-col items-start gap-4 overflow-y-auto p-5">
        <ThemeControl />
        {storedApiKey() !== null ? <Button onClick={signOut}>Sign out</Button> : null}
      </div>
    </>
  );
}
