import { QueryClient } from "@tanstack/react-query";
import { createMemoryHistory } from "@tanstack/react-router";
import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { App } from "./app.tsx";
import { createAppRouter } from "./router.tsx";

describe("App", () => {
  it("renders the home page at /", async () => {
    const router = createAppRouter({
      history: createMemoryHistory({ initialEntries: ["/"] }),
    });

    render(<App router={router} queryClient={new QueryClient()} />);

    expect(await screen.findByRole("heading", { name: "orrery" })).toBeDefined();
  });
});
