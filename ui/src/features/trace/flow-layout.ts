import {
  FLOW_LEVEL_LIMIT,
  type FlowEdge,
  type FlowGraph,
  type FlowLevel,
  type FlowNode,
} from "./flow-model.ts";

export const CARD_WIDTH = 200;
export const CARD_HEIGHT = 96;
/** The head of an open node, which also holds its 44 px control. */
export const HEAD_HEIGHT = 48;
const COLUMN_GAP = 44;
const LANE_GAP = 16;
const INSIDE = 14;
/** Room for the lines that go around the cards, and how far apart they run. */
const AROUND = 18;
const TRACK = 8;
const TRACKS = 4;

export type Box = { x: number; y: number; width: number; height: number };
export type PlacedNode = Box & { node: FlowNode; open: boolean; depth: number };
export type PlacedEnd = Box & { end: "request" | "answer" };
export type PlacedEdge = {
  key: string;
  from: string;
  to: string;
  path: string;
  /** Back to an earlier place: a loop. */
  back: boolean;
  /** The calls that started by coming this way; none on the way to the answer. */
  steps: number[];
};
export type FlowLayout = {
  width: number;
  height: number;
  nodes: PlacedNode[];
  ends: PlacedEnd[];
  edges: PlacedEdge[];
};

/** Whether a node has an inside that can be drawn. */
export const canOpen = (node: FlowNode): boolean =>
  node.inside !== null && node.inside.nodes.length <= FLOW_LEVEL_LIMIT;

type Placed = {
  width: number;
  height: number;
  nodes: PlacedNode[];
  edges: PlacedEdge[];
  boxes: Map<string, Box>;
};

const round = (value: number) => Math.round(value * 10) / 10;

/** From the right side of one box to the left side of a later one. */
function across(from: Box, to: Box): string {
  const x1 = from.x + from.width;
  const y1 = from.y + from.height / 2;
  const x2 = to.x - 5;
  const y2 = to.y + to.height / 2;
  const middle = round((x1 + x2) / 2);
  return `M${round(x1)} ${round(y1)}C${middle} ${round(y1)} ${middle} ${round(y2)} ${round(x2)} ${round(y2)}`;
}

/** Around the cards between two boxes, above them or below them, at height `y`. */
function around(from: Box, to: Box, y: number, below: boolean): string {
  const direction = to.x > from.x ? 1 : -1;
  const x1 = round(from.x + from.width / 2 + direction * 24);
  const x2 = round(to.x + to.width / 2 - direction * 24);
  const y1 = below ? from.y + from.height : from.y;
  const y2 = below ? to.y + to.height + 5 : to.y - 5;
  const bend = below ? -8 : 8;
  return (
    `M${x1} ${round(y1)}V${round(y + bend)}Q${x1} ${round(y)} ${x1 + direction * 8} ${round(y)}` +
    `H${x2 - direction * 8}Q${x2} ${round(y)} ${x2} ${round(y + bend)}V${round(y2)}`
  );
}

function placeLevel(level: FlowLevel, isOpen: (node: FlowNode) => boolean, depth: number): Placed {
  const parts = level.nodes.map((node) => {
    const open = canOpen(node) && isOpen(node);
    const inside = open ? placeLevel(node.inside as FlowLevel, isOpen, depth + 1) : null;
    return {
      node,
      open,
      inside,
      width: inside ? Math.max(inside.width + INSIDE * 2, CARD_WIDTH) : CARD_WIDTH,
      height: inside ? inside.height + HEAD_HEIGHT + INSIDE : CARD_HEIGHT,
    };
  });
  const columnOf = new Map(level.nodes.map((node) => [node.key, node.column]));
  const step = (edge: { from: string; to: string }) =>
    (columnOf.get(edge.to) ?? 0) - (columnOf.get(edge.from) ?? 0);
  const over = level.edges.filter((edge) => step(edge) > 1);
  const under = level.edges.filter((edge) => step(edge) <= 0);
  const room = (count: number) =>
    count === 0 ? 0 : AROUND + (Math.min(count, TRACKS) - 1) * TRACK;

  const columns: (typeof parts)[] = [];
  for (const part of parts) {
    (columns[part.node.column] ??= []).push(part);
  }
  const heightOf = (column: typeof parts) =>
    column.reduce((sum, part) => sum + part.height, 0) + (column.length - 1) * LANE_GAP;
  const tallest = Math.max(...columns.map(heightOf));
  const top = room(over.length);

  const nodes: PlacedNode[] = [];
  const edges: PlacedEdge[] = [];
  const boxes = new Map<string, Box>();
  let x = 0;
  for (const column of columns) {
    const width = Math.max(...column.map((part) => part.width));
    let y = top + (tallest - heightOf(column)) / 2;
    for (const part of column) {
      const box = {
        x: x + (width - part.width) / 2,
        y,
        width: part.width,
        height: part.height,
      };
      boxes.set(part.node.key, box);
      nodes.push({ ...box, node: part.node, open: part.open, depth });
      if (part.inside) {
        const dx = box.x + (part.width - part.inside.width) / 2;
        const dy = box.y + HEAD_HEIGHT;
        nodes.push(...part.inside.nodes.map((it) => ({ ...it, x: it.x + dx, y: it.y + dy })));
        edges.push(
          ...part.inside.edges.map((edge) => ({ ...edge, path: moved(edge.path, dx, dy) })),
        );
      }
      y += part.height + LANE_GAP;
    }
    x += width + COLUMN_GAP;
  }

  const box = (key: string) => boxes.get(key) as Box;
  const own = (edge: FlowEdge, path: string, back = false) =>
    edges.push({ key: `${edge.from} ${edge.to}`, ...edge, path, back });
  for (const edge of level.edges) {
    if (step(edge) === 1) {
      own(edge, across(box(edge.from), box(edge.to)));
    }
  }
  over.forEach((edge, index) =>
    own(
      edge,
      around(box(edge.from), box(edge.to), top - AROUND + 4 - (index % TRACKS) * TRACK, false),
    ),
  );
  under.forEach((edge, index) =>
    own(
      edge,
      around(
        box(edge.from),
        box(edge.to),
        top + tallest + AROUND - 4 + (index % TRACKS) * TRACK,
        true,
      ),
      true,
    ),
  );
  return { width: x - COLUMN_GAP, height: top + tallest + room(under.length), nodes, edges, boxes };
}

/** A path of this file, moved. Its commands are M, C, Q (points), H and V. */
function moved(path: string, dx: number, dy: number): string {
  return path.replace(/([MCQHV])([^MCQHV]*)/g, (_whole, command: string, numbers: string) => {
    const values = numbers.trim().split(/\s+/).map(Number);
    const next = values.map((value, index) =>
      round(command === "V" || (command !== "H" && index % 2 === 1) ? value + dy : value + dx),
    );
    return command + next.join(" ");
  });
}

/** Places a graph: left to right in time, with what ran together one above the other. */
export function layoutFlow(graph: FlowGraph, isOpen: (node: FlowNode) => boolean): FlowLayout {
  const placed = placeLevel(graph.level, isOpen, 0);
  if (graph.root === null) {
    const { width, height, nodes, edges } = placed;
    return { width, height, nodes, edges, ends: [] };
  }
  const dx = CARD_WIDTH + COLUMN_GAP;
  const height = Math.max(placed.height, CARD_HEIGHT);
  const dy = (height - placed.height) / 2;
  const shift = (box: Box): Box => ({ ...box, x: box.x + dx, y: box.y + dy });
  const y = (height - CARD_HEIGHT) / 2;
  const request = { end: "request" as const, x: 0, y, width: CARD_WIDTH, height: CARD_HEIGHT };
  const answer = {
    end: "answer" as const,
    x: dx + placed.width + COLUMN_GAP,
    y,
    width: CARD_WIDTH,
    height: CARD_HEIGHT,
  };
  const columnsEnd = Math.max(...graph.level.nodes.map((node) => node.column));
  const boxOf = (key: string) => shift(placed.boxes.get(key) as Box);
  const isLast = (key: string) =>
    graph.level.nodes.find((node) => node.key === key)?.column === columnsEnd;
  let bottom = height;
  const ends: PlacedEdge[] = [
    ...graph.level.first.map((key) => ({
      key: `request ${key}`,
      from: "request",
      to: key,
      path: across(request, boxOf(key)),
      back: false,
      steps: graph.level.nodes.find((node) => node.key === key)?.calls.slice(0, 1) ?? [],
    })),
    ...graph.level.last.map((key) => {
      const from = boxOf(key);
      let path = across(from, answer);
      if (!isLast(key)) {
        // A loop ends where it began, behind the places it went to: its answer goes around.
        bottom = height + AROUND;
        path = around(from, answer, height + AROUND - 4, true);
      }
      return { key: `${key} answer`, from: key, to: "answer", path, back: false, steps: [] };
    }),
  ];
  return {
    width: answer.x + CARD_WIDTH,
    height: bottom,
    nodes: placed.nodes.map((node) => ({ ...node, ...shift(node) })),
    ends: [request, answer],
    edges: [...placed.edges.map((edge) => ({ ...edge, path: moved(edge.path, dx, dy) })), ...ends],
  };
}
