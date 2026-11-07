import { type QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider, type RouterHistory } from "@tanstack/react-router";

import { clearApiKey } from "./api/auth.ts";
import { createQueryClient } from "./api/query-client.ts";
import { createAppRouter } from "./router.tsx";

type AppProps = {
  router: ReturnType<typeof createAppRouter>;
  queryClient: QueryClient;
};

export function App({ router, queryClient }: AppProps) {
  return (
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
}

/** The router and query client, wired so that a 401 anywhere leads to sign-in. */
export function createApp(options: { history?: RouterHistory } = {}): AppProps {
  const router = createAppRouter(options);
  const queryClient = createQueryClient({
    onUnauthorized() {
      clearApiKey();
      const { pathname, href } = router.state.location;
      if (pathname !== "/sign-in") {
        // Sign-in leaves at once if it finds workspaces, so what the refused key read
        // must go with it.
        queryClient.clear();
        void router.navigate({ to: "/sign-in", search: { redirect: href } });
      }
    },
  });
  return { router, queryClient };
}
