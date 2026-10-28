// Projects through the langsmith JS SDK (docs/contracts/langsmith-compat.md
// section 12, test 4): the JS SDK creates projects without a client id,
// reads them by name and id, lists, updates and deletes them.
import assert from "node:assert/strict";
import { test } from "node:test";

import { endpoint, makeClient, skip, uniqueProject } from "./helpers.mjs";

test("projects are created, read, listed, updated and deleted", { skip }, async () => {
  const client = makeClient();
  const name = uniqueProject("js-projects");
  const created = await client.createProject({
    projectName: name,
    description: "first",
    metadata: { team: "js" },
  });
  assert.equal(created.name, name);
  assert.ok(created.tenant_id);
  assert.equal(created.reference_dataset_id, null);
  assert.deepEqual(created.extra.metadata, { team: "js" });

  await assert.rejects(client.createProject({ projectName: name }), /409|already exists/i);
  // An upsert updates the existing project (JS always sends `extra`).
  const upserted = await client.createProject({
    projectName: name,
    upsert: true,
    metadata: { team: "js" },
  });
  assert.equal(upserted.id, created.id);

  const byName = await client.readProject({ projectName: name });
  assert.equal(byName.id, created.id);
  const byId = await client.readProject({ projectId: created.id, includeStats: true });
  assert.equal(byId.run_count, 0);
  assert.equal(await client.hasProject({ projectName: name }), true);

  const updated = await client.updateProject(created.id, { description: "second" });
  assert.equal(updated.name, name);
  assert.equal(updated.description, "second");
  assert.deepEqual(updated.extra.metadata, { team: "js" });

  const listed = [];
  for await (const project of client.listProjects({ nameContains: name })) {
    listed.push(project.id);
  }
  assert.deepEqual(listed, [created.id]);

  const stored = await (await fetch(`${endpoint}/api/v1/projects/${created.id}`)).json();
  assert.equal(stored.description, "second");

  await client.deleteProject({ projectId: created.id });
  assert.equal(await client.hasProject({ projectName: name }), false);
});
