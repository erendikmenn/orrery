import { describe, expect, it } from "vitest";

import uiDoc from "../../../docs/ui.md?raw";
import interLicense from "../../node_modules/@fontsource/inter/LICENSE?raw";
import interPackage from "../../node_modules/@fontsource/inter/package.json";
import monoLicense from "../../node_modules/@fontsource/jetbrains-mono/LICENSE?raw";
import monoPackage from "../../node_modules/@fontsource/jetbrains-mono/package.json";
import interOfl from "../../public/fonts/OFL-Inter.txt?raw";
import monoOfl from "../../public/fonts/OFL-JetBrains-Mono.txt?raw";
import notice from "../../public/fonts/NOTICE.txt?raw";
import indexCss from "../index.css?raw";
import fontsCss from "./fonts.css?raw";
import tokensCss from "./tokens.css?raw";

const COLOUR_TOKENS = [
  "bg",
  "panel",
  "side",
  "ink",
  "muted",
  "line",
  "hover",
  "sel",
  "bar",
  "mark",
  "wash",
  "accent",
  "soft",
] as const;
type Token = (typeof COLOUR_TOKENS)[number];
type Theme = "paper" | "night";

/** The approved palette: light blue, with red kept for what needs a look. */
const DESIGN: Record<Theme, Record<Token, string>> = {
  paper: {
    bg: "#F3F8FD",
    panel: "#FFFFFF",
    side: "#E6F0FA",
    ink: "#14273A",
    muted: "#4A6076",
    line: "#D3E2F0",
    hover: "#E3EEF9",
    sel: "#D3E5F7",
    bar: "#7DB1E1",
    mark: "#14609F",
    wash: "#DCEBFA",
    accent: "#B3261E",
    soft: "#FCE9E7",
  },
  night: {
    bg: "#101C29",
    panel: "#152435",
    side: "#0C1621",
    ink: "#E6EFF8",
    muted: "#9DB2C7",
    line: "#23384D",
    hover: "#1B2D41",
    sel: "#213B57",
    bar: "#4E7EAD",
    mark: "#8CC4F8",
    wash: "#1A3653",
    accent: "#FF9A8A",
    soft: "#40242A",
  },
};

const TEXT = ["ink", "muted", "accent", "mark"] as const;
const SURFACES = ["bg", "panel", "side", "hover", "sel", "wash", "soft"] as const;

/**
 * A form control's border is non-text contrast: WCAG 1.4.11 asks 3:1 against what is
 * beside it. `line` is 1.24 on paper's bg, so controls use `muted`. docs/ui.md section 2.3.
 */
const CONTROL_BORDER = "muted";

/** The ratios of CONTROL_BORDER on each surface, in the order of SURFACES. */
const CONTROL_BORDER_RATIOS: Record<Theme, number[]> = {
  paper: [6.09, 6.51, 5.64, 5.54, 5.06, 5.36, 5.56],
  night: [7.89, 7.21, 8.35, 6.42, 5.27, 5.67, 6.4],
};

/** `panel` text on `mark`, the one filled control: docs/ui.md section 2.3. */
const SOLID_RATIO: Record<Theme, number> = { paper: 6.56, night: 8.51 };

/** The table of docs/ui.md section 2.3, in the order of SURFACES. */
const RATIOS: Record<Theme, Record<(typeof TEXT)[number], number[]>> = {
  paper: {
    ink: [14.23, 15.21, 13.18, 12.94, 11.82, 12.53, 13],
    muted: [6.09, 6.51, 5.64, 5.54, 5.06, 5.36, 5.56],
    accent: [6.12, 6.54, 5.67, 5.56, 5.08, 5.39, 5.59],
    mark: [6.14, 6.56, 5.68, 5.58, 5.09, 5.4, 5.6],
  },
  night: {
    ink: [14.81, 13.53, 15.68, 12.06, 9.88, 10.65, 12.01],
    muted: [7.89, 7.21, 8.35, 6.42, 5.27, 5.67, 6.4],
    accent: [8.39, 7.67, 8.89, 6.84, 5.6, 6.04, 6.81],
    mark: [9.32, 8.51, 9.86, 7.59, 6.22, 6.7, 7.56],
  },
};

function block(selector: string): string {
  const start = tokensCss.indexOf(`${selector} {`);
  if (start < 0) {
    throw new Error(`tokens.css has no block ${selector}`);
  }
  return tokensCss.slice(start, tokensCss.indexOf("}", start));
}

function declared(selector: string): Map<string, string> {
  const values = new Map<string, string>();
  for (const match of block(selector).matchAll(/--([a-z]+):\s*(#[0-9a-fA-F]{6});/g)) {
    values.set(match[1] as string, match[2] as string);
  }
  return values;
}

const THEMES: Record<Theme, Map<string, string>> = {
  paper: declared(":root"),
  night: declared(':root[data-theme="night"]'),
};

function colour(theme: Theme, token: string): string {
  const value = THEMES[theme].get(token);
  if (!value) {
    throw new Error(`${theme} has no token ${token}`);
  }
  return value;
}

/** WCAG 2 relative luminance of a #rrggbb colour. */
function luminance(hex: string): number {
  const channels = [1, 3, 5].map((at) => {
    const value = Number.parseInt(hex.slice(at, at + 2), 16) / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  const [red = 0, green = 0, blue = 0] = channels;
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
}

function contrast(one: string, other: string): number {
  const [light, dark] = [luminance(one), luminance(other)].sort((a, b) => b - a) as [
    number,
    number,
  ];
  return (light + 0.05) / (dark + 0.05);
}

describe.each(["paper", "night"] as const)("the %s theme", (theme) => {
  it("declares exactly the tokens of the design, with its values", () => {
    expect([...THEMES[theme].keys()].sort()).toEqual([...COLOUR_TOKENS].sort());
    for (const token of COLOUR_TOKENS) {
      expect(colour(theme, token).toUpperCase()).toBe(DESIGN[theme][token]);
    }
  });

  it("gives text 4.5:1 on every surface", () => {
    const below = TEXT.flatMap((text) =>
      SURFACES.filter((surface) => contrast(colour(theme, text), colour(theme, surface)) < 4.5).map(
        (surface) => ({ theme, text, surface }),
      ),
    );
    expect(below).toEqual([]);
  });

  it("matches the contrast table of docs/ui.md", () => {
    for (const text of TEXT) {
      const measured = SURFACES.map((surface) =>
        Number(contrast(colour(theme, text), colour(theme, surface)).toFixed(2)),
      );
      expect(measured).toEqual(RATIOS[theme][text]);
    }
  });

  it("gives a form control's border 3:1 on every surface, with the ratios of docs/ui.md", () => {
    const measured = SURFACES.map((surface) =>
      Number(contrast(colour(theme, CONTROL_BORDER), colour(theme, surface)).toFixed(2)),
    );
    expect(measured).toEqual(CONTROL_BORDER_RATIOS[theme]);
    expect(Math.min(...measured)).toBeGreaterThanOrEqual(3);
    // The control's own fill is one of them.
    expect(contrast(colour(theme, CONTROL_BORDER), colour(theme, "panel"))).toBeGreaterThan(3);
  });

  it("keeps the focus ring visible on every surface", () => {
    for (const surface of SURFACES) {
      expect(contrast(colour(theme, "mark"), colour(theme, surface))).toBeGreaterThanOrEqual(3);
    }
    expect(indexCss).toContain("outline: 2px solid var(--mark);");
  });

  it("gives the text of a filled button 4.5:1, with the ratio of docs/ui.md", () => {
    const ratio = contrast(colour(theme, "panel"), colour(theme, "mark"));
    expect(Number(ratio.toFixed(2))).toBe(SOLID_RATIO[theme]);
    expect(ratio).toBeGreaterThanOrEqual(4.5);
    expect(indexCss).toMatch(
      /\.solid \{\s*background: var\(--mark\);\s*color: var\(--panel\);\s*\}/,
    );
  });
});

describe("the control border", () => {
  /** The tokens that draw lines, bars and secondary text: the candidates for a border. */
  const CANDIDATES = ["muted", "bar", "line"] as const;

  function range(theme: Theme, token: string): [string, string] {
    const ratios = SURFACES.map((surface) =>
      contrast(colour(theme, token), colour(theme, surface)),
    );
    return [Math.min(...ratios).toFixed(2), Math.max(...ratios).toFixed(2)];
  }

  it("is the one candidate at 3:1 on every surface in both themes", () => {
    const passing = CANDIDATES.filter((token) =>
      (["paper", "night"] as const).every((theme) => Number(range(theme, token)[0]) >= 3),
    );
    expect(passing).toEqual([CONTROL_BORDER]);
  });

  it("has the candidates' ratios recorded in docs/ui.md section 2.3 as measured", () => {
    const section = uiDoc.slice(uiDoc.indexOf("### 2.3"), uiDoc.indexOf("### 2.4"));
    const rows = [
      ...section.matchAll(/^\| `([a-z]+)` \| ([\d.]+) to ([\d.]+) \| ([\d.]+) to ([\d.]+) \|$/gm),
    ].map(([, token, paperLow, paperHigh, nightLow, nightHigh]) => ({
      token,
      paper: [paperLow, paperHigh],
      night: [nightLow, nightHigh],
    }));
    expect(rows).toEqual(
      CANDIDATES.map((token) => ({
        token,
        paper: range("paper", token),
        night: range("night", token),
      })),
    );
  });
});

describe("the fonts", () => {
  it("are Inter and JetBrains Mono in two variables, with the system stacks behind", () => {
    expect(tokensCss).toContain('--font-sans: "Inter", ui-sans-serif, system-ui, sans-serif;');
    expect(tokensCss).toContain('--font-mono: "JetBrains Mono", ui-monospace, monospace;');
    expect(tokensCss).not.toMatch(/@font-face|url\(/);
    expect(indexCss).toContain('@import "./design/fonts.css";');
  });

  it("come from the packages, in the weights the design uses and nothing else", () => {
    const faces = [...fontsCss.matchAll(/@font-face\s*\{([^}]*)\}/g)].map((match) => {
      const body = match[1] ?? "";
      return {
        family: /font-family: "([^"]+)"/.exec(body)?.[1],
        weight: /font-weight: (\d+)/.exec(body)?.[1],
        style: /font-style: (\w+)/.exec(body)?.[1],
        src: [...body.matchAll(/url\("([^"]+)"\)/g)].map((url) => url[1]),
      };
    });
    const sources = faces.flatMap((face) => face.src);
    expect(sources.length).toBe(faces.length);
    // A package path only: never another origin, a data: URL or a local() font.
    for (const source of sources) {
      expect(source).toMatch(/^@fontsource\/(?:inter|jetbrains-mono)\/files\/[a-z0-9-]+\.woff2$/);
    }
    expect(fontsCss).not.toMatch(/https?:|data:|local\(/);
    expect(new Set(faces.map((face) => face.style))).toEqual(new Set(["normal"]));
    const weights = (family: string) => [
      ...new Set(faces.filter((face) => face.family === family).map((face) => face.weight)),
    ];
    expect(weights("Inter")).toEqual(["400", "500", "600"]);
    expect(weights("JetBrains Mono")).toEqual(["400"]);
    expect(faces).toHaveLength(8);
  });

  it("ship with their licence unchanged and a NOTICE that names the bundled versions", () => {
    const packages = [
      {
        file: "OFL-Inter.txt",
        ...interPackage,
        shipped: interOfl,
        license: interLicense,
      },
      {
        file: "OFL-JetBrains-Mono.txt",
        ...monoPackage,
        shipped: monoOfl,
        license: monoLicense,
      },
    ];
    for (const { file, name, version, shipped, license } of packages) {
      expect(shipped).toBe(license);
      expect(shipped).toContain("SIL OPEN FONT LICENSE Version 1.1");
      expect(notice).toContain(`Package: ${name} ${version} `);
      expect(notice).toContain(`in ${file}`);
    }
  });

  it("draw data with no ligatures", () => {
    expect(indexCss).toMatch(/\.font-mono \{\s*font-variant-ligatures: none;\s*\}/);
  });
});

describe("component code", () => {
  const sources = import.meta.glob<string>("/src/**/*.{ts,tsx,css}", {
    query: "?raw",
    import: "default",
    eager: true,
  });
  const checked = Object.entries(sources).filter(
    ([path]) =>
      !path.endsWith("/design/tokens.css") && !path.endsWith(".gen.ts") && !path.includes(".test."),
  );

  it("is scanned", () => {
    expect(checked.length).toBeGreaterThan(3);
  });

  it("holds no colour value and no Tailwind palette colour", () => {
    const value = /#[0-9a-fA-F]{3,8}\b|\b(?:rgba?|hsla?|oklch)\(/;
    const palette =
      /\b(?:bg|text|border|ring|outline|fill|stroke)-(?:white|black|(?:slate|gray|zinc|neutral|stone|red|orange|amber|yellow|green|blue|indigo|violet|purple|pink|rose)-\d+)\b/;
    const offenders = checked
      .filter(([, source]) => value.test(source) || palette.test(source))
      .map(([path]) => path);
    expect(offenders).toEqual([]);
  });

  // A surface token as a text colour would escape the contrast test above. It can
  // also happen by accident: a size token named like a colour token sets both.
  it("colours text only with ink, muted, accent and mark", () => {
    const surfaceAsText = /\b(?:text|placeholder)-(?:bg|panel|side|line|hover|sel|bar|wash|soft)\b/;
    const offenders = checked.filter(([, source]) => surfaceAsText.test(source)).map(([p]) => p);
    expect(offenders).toEqual([]);
  });

  // Only a control has a border all round, and its colour must pass the 3:1 above.
  it("draws a border all round only in the control border colour", () => {
    const colours = checked.flatMap(([, source]) =>
      [...source.matchAll(/\bborder (?:border-)?([a-z]+)\b/g)].map((match) => match[1]),
    );
    expect(colours.length).toBeGreaterThan(0);
    expect([...new Set(colours)]).toEqual([CONTROL_BORDER]);
  });

  it("names no type size after a colour", () => {
    const sizes = [...tokensCss.matchAll(/--text-([a-z]+):/g)].map((match) => match[1]);
    expect(sizes.length).toBeGreaterThan(0);
    expect(sizes.filter((size) => COLOUR_TOKENS.some((token) => token === size))).toEqual([]);
  });
});

describe("the base rules of the design", () => {
  it("gives a button the pointer of a link, unless it is disabled", () => {
    expect(indexCss).toMatch(/button:not\(:disabled\)\s*\{\s*cursor: pointer;\s*\}/);
  });
});
