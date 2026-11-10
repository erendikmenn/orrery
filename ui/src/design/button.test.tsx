import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";

import { Button, STANDALONE_LINK } from "./button.tsx";

describe("Button", () => {
  it("is a 44 px touch target both ways, whatever its label", () => {
    render(<Button>Ok</Button>);

    const classes = screen.getByRole("button", { name: "Ok" }).className.split(" ");
    expect(classes).toContain("min-h-11");
    expect(classes).toContain("min-w-11");
  });

  it("changes its text on hover, since a hovered row has the same fill", () => {
    render(<Button>Edit</Button>);

    const classes = screen.getByRole("button", { name: "Edit" }).className.split(" ");
    expect(classes).toContain("not-aria-disabled:hover:text-ink");
  });
});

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
