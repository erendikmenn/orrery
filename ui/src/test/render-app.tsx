import { createMemoryHistory } from "@tanstack/react-router";
import { render } from "@testing-library/react";
import { vi } from "vitest";

import { App, createApp } from "../app.tsx";
import { type FakeRoutes, fakeApi } from "./fake-api.ts";

/** The whole app at `path`, with a fake fetch as its only boundary. */
export function renderApp(path: string, routes: FakeRoutes) {
  const api = fakeApi(routes);
  vi.stubGlobal("fetch", api.fetch);
  const app = createApp({ history: createMemoryHistory({ initialEntries: [path] }) });
  render(<App {...app} />);
  return { api, router: app.router, queryClient: app.queryClient };
}
