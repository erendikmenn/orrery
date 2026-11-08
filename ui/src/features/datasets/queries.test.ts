import { QueryClient } from "@tanstack/react-query";
import { describe, expect, it } from "vitest";

import { afterDatasetWrite, afterTagWrite } from "./queries.ts";

const WORKSPACE = "w1";
const DATASET = "d1";

const keyOf = {
  examples: [WORKSPACE, "examples", DATASET, {}],
  versions: [WORKSPACE, "versions", DATASET],
  dataset: [WORKSPACE, "dataset", DATASET],
  datasets: [WORKSPACE, "datasets", {}],
  example: [WORKSPACE, "example", DATASET, "e1", {}],
} as const;
const OTHER_DATASET_EXAMPLES = [WORKSPACE, "examples", "d2", {}] as const;

function seeded(): QueryClient {
  const client = new QueryClient();
  const twoPages = { pages: ["first", "second"], pageParams: [null, "more"] };
  for (const key of [...Object.values(keyOf), OTHER_DATASET_EXAMPLES]) {
    client.setQueryData(key, twoPages);
  }
  return client;
}

const invalidated = (client: QueryClient, key: readonly unknown[]) =>
  client.getQueryState(key)?.isInvalidated ?? false;

describe("afterDatasetWrite", () => {
  it.each([
    ["examples", keyOf.examples],
    ["versions", keyOf.versions],
    ["the dataset", keyOf.dataset],
    ["the list of datasets", keyOf.datasets],
    ["an example", keyOf.example],
  ])("reads %s again", (_, key) => {
    const client = seeded();
    afterDatasetWrite(client, WORKSPACE, DATASET);
    expect(invalidated(client, key)).toBe(true);
  });

  it("keeps only the first page of the examples: a write moves what the others held", () => {
    const client = seeded();
    afterDatasetWrite(client, WORKSPACE, DATASET);
    expect(client.getQueryData(keyOf.examples)).toEqual({ pages: ["first"], pageParams: [null] });
  });

  it("leaves another dataset alone", () => {
    const client = seeded();
    afterDatasetWrite(client, WORKSPACE, DATASET);
    expect(invalidated(client, OTHER_DATASET_EXAMPLES)).toBe(false);
    expect(
      (client.getQueryData(OTHER_DATASET_EXAMPLES) as { pages: unknown[] }).pages,
    ).toHaveLength(2);
  });
});

describe("afterTagWrite", () => {
  it.each([
    ["versions", keyOf.versions],
    ["examples", keyOf.examples],
  ])("asks for %s again", (_, key) => {
    const client = seeded();
    afterTagWrite(client, WORKSPACE, DATASET);
    expect(invalidated(client, key)).toBe(true);
  });

  it("leaves what a tag does not change", () => {
    const client = seeded();
    afterTagWrite(client, WORKSPACE, DATASET);
    expect(invalidated(client, keyOf.dataset)).toBe(false);
    expect(invalidated(client, keyOf.datasets)).toBe(false);
    expect(client.getQueryData(keyOf.examples)).toMatchObject({ pages: ["first", "second"] });
  });
});
