import { describe, expect, it } from "vitest";

import { ROOTED_TRACE, TRACE_ID, skeleton } from "../../test/fixtures.ts";
import { CARD_HEIGHT, CARD_WIDTH, type PlacedNode, layoutFlow } from "./flow-layout.ts";
import {
  FLOW_STEP_LIMIT,
  type FlowGraph,
  flowOf,
  nodesOf,
  openedAtFirst,
  wavesOf,
} from "./flow-model.ts";
import { type StepRow, originOf, prepareTrace } from "./trace-model.ts";

const START = Date.parse("2026-11-07T11:58:00Z");
const clock = (ms: number) => new Date(START + ms).toISOString();

type Step = [
  id: string,
  depth: number,
  from: number,
  to: number | null,
  more?: Partial<Parameters<typeof skeleton>[0]>,
];

/** The rows of a trace from (id, depth, start, end), in milliseconds. The id names the step. */
function rowsOf(steps: Step[]): StepRow[] {
  return prepareTrace({
    trace_id: TRACE_ID,
    ...ROOTED_TRACE,
    runs: steps.map(([id, depth, from, to, more]) =>
      skeleton({
        id,
        depth,
        name: id,
        start_time: clock(from),
        end_time: to === null ? null : clock(to),
        status: to === null ? "pending" : "success",
        latency_ms: to === null ? null : to - from,
        ...more,
      }),
    ),
    run_count: steps.length,
  } as Parameters<typeof prepareTrace>[0]).rows;
}

const graphOf = (rows: StepRow[]) => flowOf(rows) as FlowGraph;
const places = (graph: FlowGraph) =>
  graph.level.nodes.map((node) => [node.name, node.column, node.lane, node.calls]);

/** An agent that asks its model, uses a tool, asks again, uses another, and answers. */
const LOOP = rowsOf([
  ["agent", 0, 0, 100],
  ["m1", 1, 0, 10, { name: "model" }],
  ["s1", 1, 10, 30, { name: "search", run_type: "tool" }],
  ["m2", 1, 30, 40, { name: "model" }],
  ["c1", 1, 40, 60, { name: "calculator", run_type: "tool" }],
  ["m3", 1, 60, 99, { name: "model" }],
]);

describe("wavesOf", () => {
  it("puts together what overlapped, and apart what came after", () => {
    const rows = rowsOf([
      ["a", 0, 0, 10],
      ["b", 0, 2, 20],
      ["c", 0, 12, 18],
      ["d", 0, 20, 30],
      ["e", 0, 30, null],
      ["f", 0, 40, 50],
    ]);
    // c overlaps b but not a, which was over: it is not one of their wave.
    expect(wavesOf(rows, [0, 1, 2, 3, 4, 5])).toEqual([[0, 1], [2], [3], [4, 5]]);
  });

  it("keeps steps without a duration in the order they came", () => {
    const rows = rowsOf([
      ["a", 0, 5, 5],
      ["b", 0, 5, 5],
    ]);
    expect(wavesOf(rows, [0, 1])).toEqual([[0], [1]]);
  });
});

describe("flowOf", () => {
  it("makes one place of every call of a name, and an edge back of a loop", () => {
    const graph = graphOf(LOOP);
    expect(graph.root).toBe(0);
    expect(places(graph)).toEqual([
      ["model", 0, 0, [1, 3, 5]],
      ["search", 1, 0, [2]],
      ["calculator", 2, 0, [4]],
    ]);
    expect(graph.level.edges).toEqual([
      { from: "m1", to: "s1", steps: [2] },
      { from: "s1", to: "m1", steps: [3] },
      { from: "m1", to: "c1", steps: [4] },
      { from: "c1", to: "m1", steps: [5] },
    ]);
    expect(graph.level.first).toEqual(["m1"]);
    expect(graph.level.last).toEqual(["m1"]);
  });

  it("puts what ran at the same time in one column, joined to what came before and after", () => {
    const graph = graphOf(
      rowsOf([
        ["root", 0, 0, 100],
        ["plan", 1, 0, 10],
        ["web", 1, 10, 50],
        ["docs", 1, 12, 40],
        ["write", 1, 50, 100],
      ]),
    );
    expect(places(graph)).toEqual([
      ["plan", 0, 0, [1]],
      ["web", 1, 0, [2]],
      ["docs", 1, 1, [3]],
      ["write", 2, 0, [4]],
    ]);
    expect(graph.level.edges).toHaveLength(4);
  });

  it("tells a tool from a model of the same name", () => {
    const graph = graphOf(
      rowsOf([
        ["root", 0, 0, 100],
        ["a", 1, 0, 10, { name: "x", run_type: "llm" }],
        ["b", 1, 10, 20, { name: "x", run_type: "tool" }],
      ]),
    );
    expect(graph.level.nodes).toHaveLength(2);
  });

  it("gathers what is inside every call of a place", () => {
    const graph = graphOf(
      rowsOf([
        ["root", 0, 0, 100],
        ["r1", 1, 0, 40, { name: "researcher" }],
        ["a", 2, 0, 20, { name: "model" }],
        ["b", 2, 20, 40, { name: "search" }],
        ["r2", 1, 40, 80, { name: "researcher" }],
        ["c", 2, 40, 80, { name: "model" }],
      ]),
    );
    const [researcher] = graph.level.nodes;
    expect(researcher?.calls).toEqual([1, 4]);
    expect(researcher?.inside?.nodes.map((node) => [node.name, node.calls])).toEqual([
      ["model", [2, 5]],
      ["search", [3]],
    ]);
    // The second call did not follow the first one's search: nothing joins them.
    expect(researcher?.inside?.edges).toEqual([{ from: "a", to: "b", steps: [3] }]);
    expect(nodesOf(graph).map((node) => node.key)).toEqual(["r1", "b", "a"]);
  });

  it("draws a trace of one step as that step, and several roots without a request", () => {
    const one = graphOf(rowsOf([["only", 0, 0, 10]]));
    expect(one.root).toBe(0);
    expect(places(one)).toEqual([["only", 0, 0, [0]]]);
    expect(one.level.nodes[0]?.inside).toBeNull();

    const two = graphOf(
      rowsOf([
        ["a", 0, 0, 10],
        ["b", 0, 10, 20],
      ]),
    );
    expect(two.root).toBeNull();
    expect(two.level.nodes).toHaveLength(2);
  });

  it("keeps two parents that never arrived apart", () => {
    const missing = { placeholder: true, name: null, run_type: null };
    const graph = graphOf(
      rowsOf([
        ["p", 0, 0, null, missing],
        ["a", 1, 0, 10],
        ["q", 0, 20, null, missing],
        ["b", 1, 20, 30],
      ]),
    );
    expect(graph.root).toBeNull();
    expect(graph.level.nodes.map((node) => node.key)).toEqual(["p", "q"]);
  });

  it("thins the lines between two crowds, and still reaches every one", () => {
    const crowd = (from: number, to: number, name: string) =>
      Array.from({ length: 20 }, (_, index): Step => [`${name}${index}`, 1, from, to]);
    const graph = graphOf(
      rowsOf([["root", 0, 0, 20], ...crowd(0, 10, "a"), ...crowd(10, 20, "b")]),
    );
    expect(graph.level.edges).toHaveLength(39);
    expect(new Set(graph.level.edges.map((edge) => edge.from)).size).toBe(20);
    expect(new Set(graph.level.edges.map((edge) => edge.to)).size).toBe(20);
  });

  it("is not drawn for a trace whose steps are too many different things", () => {
    const many = Array.from({ length: 201 }, (_, index): Step => [
      `s${index}`,
      1,
      index,
      index + 1,
    ]);
    expect(flowOf(rowsOf([["root", 0, 0, 300], ...many]))).toBeNull();
    expect(flowOf(rowsOf([["root", 0, 0, 300], ...many.slice(1)]))).not.toBeNull();
  });

  it("is not drawn for no steps, or for too many", () => {
    expect(flowOf([])).toBeNull();
    const row = LOOP[1] as StepRow;
    expect(flowOf(Array.from({ length: FLOW_STEP_LIMIT + 1 }, () => row))).toBeNull();
  });
});

describe("openedAtFirst", () => {
  it("opens the levels that fit, whole levels only", () => {
    const nested = graphOf(
      rowsOf([
        ["root", 0, 0, 100],
        ["agent", 1, 0, 50],
        ["model", 2, 0, 50],
        ["other", 1, 50, 100],
      ]),
    );
    expect([...openedAtFirst(nested)]).toEqual(["agent"]);

    const wide = graphOf(
      rowsOf([
        ["root", 0, 0, 100],
        ["agent", 1, 0, 100],
        ...Array.from({ length: 40 }, (_, index): Step => [`s${index}`, 2, index, index + 1]),
      ]),
    );
    expect(openedAtFirst(wide).size).toBe(0);
  });
});

describe("originOf", () => {
  const failed = { status: "error" as const };

  it("is the innermost failed step of the first failure", () => {
    const rows = rowsOf([
      ["root", 0, 0, 100, failed],
      ["fine", 1, 0, 10],
      ["agent", 1, 10, 50, failed],
      ["model", 2, 10, 20],
      ["tool", 2, 20, 50, failed],
      ["later", 1, 50, 60, failed],
    ]);
    expect(originOf(rows)).toBe("tool");
  });

  it("is a step the agent recovered from, and nothing when nothing failed", () => {
    expect(
      originOf(
        rowsOf([
          ["root", 0, 0, 100],
          ["tool", 1, 0, 10, failed],
        ]),
      ),
    ).toBe("tool");
    expect(originOf(LOOP)).toBeNull();
  });
});

describe("layoutFlow", () => {
  const inside = (outer: PlacedNode, inner: PlacedNode) =>
    inner.x >= outer.x &&
    inner.y >= outer.y &&
    inner.x + inner.width <= outer.x + outer.width &&
    inner.y + inner.height <= outer.y + outer.height;
  const apart = (a: PlacedNode, b: PlacedNode) =>
    a.x + a.width <= b.x || b.x + b.width <= a.x || a.y + a.height <= b.y || b.y + b.height <= a.y;

  const NESTED = graphOf(
    rowsOf([
      ["root", 0, 0, 100],
      ["plan", 1, 0, 10],
      ["agent", 1, 10, 60],
      ["m1", 2, 10, 20, { name: "model" }],
      ["web", 2, 20, 40],
      ["docs", 2, 21, 39],
      ["m2", 2, 40, 60, { name: "model" }],
      ["write", 1, 60, 100],
    ]),
  );

  it("runs from the request to the answer, left to right, with nothing overlapping", () => {
    const layout = layoutFlow(NESTED, () => true);
    const [request, answer] = layout.ends;
    expect([request?.end, request?.x]).toEqual(["request", 0]);
    expect((answer?.x ?? 0) + CARD_WIDTH).toBe(layout.width);

    const top = layout.nodes.filter((node) => node.depth === 0);
    expect(top.map((node) => node.node.name)).toEqual(["plan", "agent", "write"]);
    expect(top.every((node, index) => index === 0 || node.x > (top[index - 1]?.x ?? 0))).toBe(true);
    const agent = top[1] as PlacedNode;
    const inner = layout.nodes.filter((node) => node.depth === 1);
    expect(inner).toHaveLength(3);
    for (const node of inner) {
      expect(inside(agent, node)).toBe(true);
    }
    for (const group of [top, inner]) {
      group.forEach((a, index) => {
        for (const b of group.slice(index + 1)) {
          expect(apart(a, b)).toBe(true);
        }
      });
    }
    for (const box of [...layout.nodes, ...layout.ends]) {
      expect(box.y).toBeGreaterThanOrEqual(0);
      expect(box.y + box.height).toBeLessThanOrEqual(layout.height);
    }
  });

  it("draws every line within the picture, and marks the ones that go back", () => {
    const layout = layoutFlow(NESTED, () => true);
    for (const { path } of layout.edges) {
      const numbers = path.match(/-?[\d.]+/g)?.map(Number) ?? [];
      expect(numbers.length).toBeGreaterThan(3);
      expect(numbers.every((value) => value >= 0)).toBe(true);
    }
    expect(layout.edges.filter((edge) => edge.back).map((edge) => edge.key)).toEqual([
      "web m1",
      "docs m1",
    ]);
  });

  it("draws a closed node as one card, without what is inside", () => {
    const layout = layoutFlow(NESTED, () => false);
    expect(layout.nodes.map((node) => [node.open, node.height])).toEqual([
      [false, CARD_HEIGHT],
      [false, CARD_HEIGHT],
      [false, CARD_HEIGHT],
    ]);
    expect(layout.edges.map((edge) => edge.key)).toEqual([
      "plan agent",
      "agent write",
      "request plan",
      "write answer",
    ]);
  });

  it("leaves a loop's answer around the places it went to", () => {
    const layout = layoutFlow(graphOf(LOOP), () => true);
    const answer = layout.edges.find((edge) => edge.to === "answer");
    expect(answer?.path).toMatch(/V/);
    expect(layout.edges.filter((edge) => edge.back)).toHaveLength(2);
  });
});
