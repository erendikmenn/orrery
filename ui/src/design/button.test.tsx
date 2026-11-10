import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Button, STANDALONE_LINK } from "./button.tsx";

describe("touch targets", () => {
  it("keeps a button with a short word 44 px wide as well as tall", () => {
    render(<Button>Edit</Button>);
    expect(screen.getByRole("button", { name: "Edit" }).className).toContain("min-w-11");
  });

  it("keeps a standalone link with a short word 44 px wide as well as tall", () => {
    expect(STANDALONE_LINK).toContain("min-w-11");
    expect(STANDALONE_LINK).toContain("min-h-11");
  });
});
