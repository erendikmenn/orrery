import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Button } from "./button.tsx";

describe("Button", () => {
  it("is a 44 px touch target both ways, whatever its label", () => {
    render(<Button>Ok</Button>);

    const classes = screen.getByRole("button", { name: "Ok" }).className.split(" ");
    expect(classes).toContain("min-h-11");
    expect(classes).toContain("min-w-11");
  });
});
