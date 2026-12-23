/**
 * The command that runs an agent from an edited step. Its words come from the trace, which
 * anything with an API key can write, and it is pasted into a terminal.
 */
import type { StepRow } from "../trace/trace-model.ts";

/** Letters a shell takes as they are. */
const PLAIN = /^[\w@%+=:,./-]+$/;
/** Characters that move a terminal's cursor, end a paste or turn text around. */
const UNSEEN = /\p{C}|\p{Zl}|\p{Zp}/u;

const quoted = (word: string) => (PLAIN.test(word) ? word : `'${word.replaceAll("'", `'\\''`)}'`);

/** Whether a name can stand in a command and be read there for what it is. */
export const canBeTyped = (word: string): boolean => word !== "" && !UNSEEN.test(word);

export function commandOf(replayId: string, agent: string, allow: readonly string[]): string {
  return [
    "orrery-replay",
    replayId,
    quoted(agent),
    // With `=`, a name that starts with a dash is no option of its own.
    ...allow.map((name) => `--allow=${quoted(name)}`),
  ].join(" ");
}

/**
 * The names that need a yes to run again: everything but model calls and the functions that
 * only ever held other steps. The edited step comes first, then the order they ran in.
 */
export function needYes(rows: readonly StepRow[], editedId: string): string[] {
  const steps = rows.filter((row) => !row.placeholder && row.depth > 0 && row.name !== null);
  const kindOf = (row: StepRow) => JSON.stringify([row.name, row.runType]);
  const works = new Set(
    steps.filter((row) => row.runType !== "chain" || !row.hasChildren).map(kindOf),
  );
  const asks = steps.filter((row) => row.runType !== "llm" && works.has(kindOf(row)));
  const edited = asks.find((row) => row.id === editedId);
  return [...new Set([...(edited ? [edited] : []), ...asks].map((row) => row.name as string))];
}

/** A first guess at where the agent starts: its trace is named after the function. */
export const guessAgent = (rootName: string | null | undefined): string =>
  `my_agent:${rootName && /^[A-Za-z_]\w*$/.test(rootName) ? rootName : "run"}`;
