import type { StepRow } from "./trace-model.ts";

/** Above this many steps the flow is not drawn: docs/ui.md section 7.4. */
export const FLOW_STEP_LIMIT = 5000;
/**
 * The most places one level may hold. A larger one inside a place is counted, not drawn, and
 * a trace whose own steps are that many different things has no flow to draw.
 */
export const FLOW_LEVEL_LIMIT = 200;
/** The most lines between two waves before they are thinned out. */
const CROSSINGS = 64;
/** How many cards are opened by themselves when a trace is first drawn. */
const OPEN_CARDS = 24;

/** One place of the architecture: every call of the same name and type in one parent. */
export type FlowNode = {
  /** The id of its first call, which a later poll does not change. */
  key: string;
  name: string | null;
  runType: string | null;
  placeholder: boolean;
  /** Its calls as indexes of `rows`, in the order they started. */
  calls: number[];
  column: number;
  lane: number;
  inside: FlowLevel | null;
};

export type FlowEdge = {
  from: string;
  to: string;
  /** The calls of `to` that started by coming this way, as indexes of `rows`. */
  steps: number[];
};

export type FlowLevel = {
  nodes: FlowNode[];
  edges: FlowEdge[];
  /** The nodes the work enters at, and those it leaves from. */
  first: string[];
  last: string[];
};

export type FlowGraph = {
  /** The one root of the trace, drawn as its request and its answer; null when there are more. */
  root: number | null;
  level: FlowLevel;
};

const at = (rows: StepRow[], index: number) => rows[index] as StepRow;

function childrenOf(rows: StepRow[], parent: number): number[] {
  const out: number[] = [];
  const end = at(rows, parent).subtreeEnd;
  for (let index = parent + 1; index < end; index = at(rows, index).subtreeEnd) {
    out.push(index);
  }
  return out;
}

/**
 * Steps that ran at the same time, together; what started once they were over, after them.
 * A step joins a wave only when it overlaps all of it.
 */
export function wavesOf(rows: StepRow[], steps: number[]): number[][] {
  const waves: number[][] = [];
  let firstEnd = -Infinity;
  for (const step of [...steps].sort((a, b) => at(rows, a).startMs - at(rows, b).startMs)) {
    const row = at(rows, step);
    const end = row.endMs ?? Infinity;
    const wave = waves.at(-1);
    if (wave && row.startMs < firstEnd) {
      wave.push(step);
      firstEnd = Math.min(firstEnd, end);
    } else {
      waves.push([step]);
      firstEnd = end;
    }
  }
  return waves;
}

/** One level: the steps right under `parents`, which are the calls of one node. */
function levelOf(rows: StepRow[], groups: number[][]): FlowLevel | null {
  const nodes = new Map<string, FlowNode & { firstWave: number }>();
  const edges = new Map<string, FlowEdge>();
  let first: string[] = [];
  let last: string[] = [];
  let wavesBefore = 0;

  for (const steps of groups) {
    const waves = wavesOf(rows, steps);
    let before: string[] = [];
    waves.forEach((wave, order) => {
      const here = new Map<string, number[]>();
      for (const step of wave) {
        const row = at(rows, step);
        // A parent that never arrived is one of its own: nothing says two are the same.
        const place = row.placeholder ? row.id : `${row.runType ?? ""}\n${row.name ?? ""}`;
        const known = nodes.get(place);
        if (known) {
          known.calls.push(step);
        } else {
          nodes.set(place, {
            key: row.id,
            name: row.name,
            runType: row.runType,
            placeholder: row.placeholder,
            calls: [step],
            column: 0,
            lane: 0,
            inside: null,
            firstWave: wavesBefore + order,
          });
        }
        const { key } = nodes.get(place) as FlowNode;
        here.set(key, [...(here.get(key) ?? []), step]);
      }
      const crowded = before.length * here.size > CROSSINGS;
      for (const [fromPlace, from] of before.entries()) {
        for (const [toPlace, [to, calls]] of [...here].entries()) {
          // All to all would be a black square: one end of each side stands for the rest.
          if (from !== to && !(crowded && fromPlace > 0 && toPlace > 0)) {
            const edge = edges.get(`${from} ${to}`);
            edges.set(`${from} ${to}`, { from, to, steps: [...(edge?.steps ?? []), ...calls] });
          }
        }
      }
      if (first.length === 0) {
        first = [...here.keys()];
      }
      before = [...here.keys()];
    });
    last = before.length > 0 ? before : last;
    wavesBefore += waves.length;
  }

  if (nodes.size === 0) {
    return null;
  }
  const columns = [...new Set([...nodes.values()].map((node) => node.firstWave))].sort(
    (a, b) => a - b,
  );
  const columnOf = new Map(columns.map((wave, column) => [wave, column]));
  const lanes = new Map<number, number>();
  return {
    nodes: [...nodes.values()].map(({ firstWave, ...node }) => {
      const column = columnOf.get(firstWave) ?? 0;
      const lane = lanes.get(column) ?? 0;
      lanes.set(column, lane + 1);
      return { ...node, column, lane };
    }),
    edges: [...edges.values()],
    first,
    last,
  };
}

/**
 * The architecture a trace went through. The steps of one parent become one node per name
 * and type, joined in the order the work moved between them, so a loop is an edge back.
 */
export function flowOf(rows: StepRow[]): FlowGraph | null {
  if (rows.length === 0 || rows.length > FLOW_STEP_LIMIT) {
    return null;
  }
  const tops: number[] = [];
  for (let index = 0; index < rows.length; index = at(rows, index).subtreeEnd) {
    tops.push(index);
  }
  const only = tops.length === 1 && !at(rows, 0).placeholder ? 0 : null;
  const under = only === null ? tops : childrenOf(rows, only);
  // A trace of one step is that step between its request and its answer.
  const level = levelOf(rows, [under.length > 0 ? under : tops]);
  if (level === null || level.nodes.length > FLOW_LEVEL_LIMIT) {
    return null;
  }
  const waiting = under.length > 0 ? [...level.nodes] : [];
  for (let node = waiting.pop(); node; node = waiting.pop()) {
    node.inside = levelOf(
      rows,
      node.calls.map((call) => childrenOf(rows, call)),
    );
    waiting.push(...(node.inside?.nodes ?? []));
  }
  return { root: only, level };
}

/** Which nodes show their inside at first: level by level, while the picture stays readable. */
export function openedAtFirst(graph: FlowGraph): ReadonlySet<string> {
  const open = new Set<string>();
  let level = graph.level.nodes;
  let cards = level.length;
  while (level.length > 0) {
    const holders = level.filter((node) => node.inside !== null);
    const inside = holders.flatMap((node) => node.inside?.nodes ?? []);
    cards += inside.length;
    if (inside.length === 0 || cards > OPEN_CARDS) {
      break;
    }
    for (const node of holders) {
      open.add(node.key);
    }
    level = inside;
  }
  return open;
}

/** Every node, outer before inner. */
export function nodesOf(graph: FlowGraph): FlowNode[] {
  const out: FlowNode[] = [];
  const waiting = [...graph.level.nodes];
  for (let node = waiting.pop(); node; node = waiting.pop()) {
    out.push(node);
    waiting.push(...(node.inside?.nodes ?? []));
  }
  return out;
}
