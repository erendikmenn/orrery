// Run attachments from the langsmith JS SDK against an orrery that
// requires API keys (docs/contracts/langsmith-compat.md sections 7.3 and
// 12, test 10): the bytes read back exactly through readRun and listRuns,
// the self-authorizing URL needs no key, and an expired or tampered URL is
// refused with 403.
import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import { test } from "node:test";

import { Client } from "langsmith";
import { getCurrentRunTree, traceable } from "langsmith/traceable";

import { uniqueProject } from "./helpers.mjs";

const authEndpoint = process.env.ORRERY_E2E_AUTH_ENDPOINT?.replace(/\/+$/, "");
const apiKey = process.env.ORRERY_E2E_API_KEY;
const signingKey = process.env.ORRERY_E2E_URL_SIGNING_KEY;
const skip =
  authEndpoint && apiKey && signingKey
    ? false
    : "the authenticated orrery is not configured; run the suite with `just e2e`";

// The SDK refuses attachment names with periods.
const NAME = "notes";

/** `token` re-signed with `payload` changes (the URL signing key is known here). */
function resign(token, change) {
  const [payload] = token.split(".");
  const fields = JSON.parse(Buffer.from(payload, "base64url").toString("utf8"));
  const changed = Buffer.from(JSON.stringify({ ...fields, ...change })).toString("base64url");
  const signature = createHmac("sha256", Buffer.from(signingKey, "base64"))
    .update(changed)
    .digest("base64url");
  return `${changed}.${signature}`;
}

test("a run attachment reads back byte for byte with authentication on", { skip }, async () => {
  const client = new Client({ apiUrl: `${authEndpoint}/langsmith`, apiKey });
  const project = uniqueProject("js-attachment");
  // Over the offload threshold, every byte value.
  const bytes = Uint8Array.from({ length: 70_000 }, (_, i) => (i * 31 + 7) % 256);
  let runId;
  const traced = traceable(
    async ({ question }) => {
      runId = getCurrentRunTree().id;
      return { answer: `${question}!` };
    },
    {
      name: "with-attachment",
      client,
      project_name: project,
      tracingEnabled: true,
      extractAttachments: (input) => [{ [NAME]: ["application/octet-stream", bytes] }, input],
    },
  );
  await traced({ question: "attach" });
  await client.awaitPendingTraceBatches();

  // Without a key, or with a wrong one, nothing is read.
  const anonymous = await fetch(`${authEndpoint}/langsmith/runs/${runId}`);
  assert.equal(anonymous.status, 401);
  const wrong = new Client({
    apiUrl: `${authEndpoint}/langsmith`,
    apiKey: `orr_aaaaaaaaaaaa_${"A".repeat(43)}`,
  });
  await assert.rejects(wrong.readRun(runId));

  const run = await client.readRun(runId);
  const entry = run.s3_urls?.[`attachment.${NAME}`];
  assert.ok(entry, JSON.stringify(run.s3_urls));
  const url = new URL(entry.presigned_url);
  assert.equal(url.origin, authEndpoint);
  // The URL authorizes the download by itself: no key.
  const downloaded = await fetch(url);
  assert.equal(downloaded.status, 200);
  assert.deepEqual(new Uint8Array(await downloaded.arrayBuffer()), bytes);

  // listRuns's default selection leaves s3_urls out; asked for, they come.
  const listed = [];
  for await (const item of client.listRuns({ projectName: project, select: ["id", "s3_urls"] })) {
    listed.push(item);
  }
  assert.equal(listed.length, 1);
  const listedUrl = listed[0].s3_urls?.[`attachment.${NAME}`]?.presigned_url;
  assert.ok(listedUrl);
  const again = await fetch(listedUrl);
  assert.equal(again.status, 200);
  assert.deepEqual(new Uint8Array(await again.arrayBuffer()), bytes);

  // An expired token, validly signed, and a tampered one: 403.
  const token = url.pathname.split("/").pop();
  const expired = new URL(url);
  expired.pathname = url.pathname.replace(token, resign(token, { e: 1_000_000 }));
  const refused = await fetch(expired);
  assert.equal(refused.status, 403);
  assert.deepEqual(await refused.json(), { detail: "invalid or expired attachment URL" });
  const tampered = new URL(url);
  const flipped = token.endsWith("A") ? "B" : "A";
  tampered.pathname = url.pathname.replace(token, `${token.slice(0, -1)}${flipped}`);
  assert.equal((await fetch(tampered)).status, 403);
});
