import { useMutation, useQueryClient } from "@tanstack/react-query";
import { useEffect, useId, useRef, useState } from "react";

import { inWorkspace } from "../../api/client.ts";
import { ApiError } from "../../api/errors.ts";
import type { components } from "../../api/schema.gen.ts";
import { Button } from "../../design/button.tsx";
import { FIELD, Field } from "../../design/field.tsx";
import { StateView } from "../../design/state-view.tsx";
import { MonoValue } from "../../design/values.tsx";
import { type Project, projectWriteKey, refreshProjects, useProject } from "./use-projects.ts";

type ProjectCreate = components["schemas"]["ProjectCreate"];
type ProjectUpdate = components["schemas"]["ProjectUpdate"];

const PANEL = "mx-5 mt-3 flex flex-col gap-3 rounded-md bg-panel p-3";

type ProjectFields = { name: string; description: string };
type FieldName = keyof ProjectFields;

/** Which field a refusal is about: 409 is a taken name, 400 says in `details.field`. */
function refusedField(error: unknown): FieldName | null {
  if (!(error instanceof ApiError)) {
    return null;
  }
  if (error.status === 409) {
    return "name";
  }
  return error.status === 400 && (error.field === "name" || error.field === "description")
    ? error.field
    : null;
}

/** Says a write is on its way. Always there: a live region only speaks when its text changes. */
function Sending({ pending }: { pending: boolean }) {
  return <output className="self-center text-muted">{pending ? "Sending ..." : null}</output>;
}

/** What a refused field says, with the response's request id when there was a response. */
function FieldRefusal({ id, error, message }: { id: string; error: unknown; message: string }) {
  const requestId = error instanceof ApiError ? error.requestId : null;
  return (
    <div id={id} role="alert" className="flex flex-col gap-1 wrap-anywhere">
      <p className="font-medium text-accent">{message}</p>
      {requestId ? (
        <p className="text-muted">
          Request id <MonoValue>{requestId}</MonoValue>
        </p>
      ) : null}
    </div>
  );
}

type ProjectFormProps = {
  heading: string;
  submitLabel: string;
  initial: ProjectFields;
  pending: boolean;
  error: unknown;
  onSubmit: (fields: ProjectFields) => void;
  onCancel: () => void;
};

/**
 * The fields are read from the form when it is sent, so a failed save keeps what was
 * typed and Try again sends it as it stands then. Only the name and the description
 * are edited here: `heartbeat_ttl_seconds` is reserved.
 */
function ProjectForm({
  heading,
  submitLabel,
  initial,
  pending,
  error,
  onSubmit,
  onCancel,
}: ProjectFormProps) {
  const form = useRef<HTMLFormElement>(null);
  const nameInput = useRef<HTMLInputElement>(null);
  const descriptionInput = useRef<HTMLInputElement>(null);
  const submitButton = useRef<HTMLButtonElement>(null);
  const baseId = useId();
  const [blank, setBlank] = useState(false);

  useEffect(() => {
    nameInput.current?.focus();
  }, []);

  const field = refusedField(error);

  // A refused field takes the focus, so its message is what is heard and typed over.
  useEffect(() => {
    if (field === "name") {
      nameInput.current?.focus();
    } else if (field === "description") {
      descriptionInput.current?.focus();
    }
  }, [field]);

  const send = () => {
    const data = new FormData(form.current ?? undefined);
    const name = String(data.get("name") ?? "");
    const description = String(data.get("description") ?? "");
    if (name === "") {
      setBlank(true);
      nameInput.current?.focus();
      return;
    }
    setBlank(false);
    onSubmit({ name, description });
  };

  // Try again goes away once pressed, so the keyboard's place moves to what stays.
  const retry = () => {
    submitButton.current?.focus();
    send();
  };

  const nameRefusal = blank
    ? "A project needs a name."
    : field === "name"
      ? messageOf(error)
      : null;
  const descriptionRefusal = field === "description" ? messageOf(error) : null;
  const nameMessage = `${baseId}-name-message`;
  const descriptionMessage = `${baseId}-description-message`;

  return (
    <form
      ref={form}
      aria-label={heading}
      onSubmit={(event) => {
        event.preventDefault();
        send();
      }}
      className={PANEL}
    >
      <h2 className="text-heading font-semibold wrap-anywhere">{heading}</h2>
      <div className="grid grid-cols-[repeat(auto-fill,minmax(min(240px,100%),1fr))] gap-3">
        <div className="flex flex-col gap-1">
          <Field label="Name" required>
            <input
              ref={nameInput}
              name="name"
              autoComplete="off"
              aria-required="true"
              defaultValue={initial.name}
              aria-invalid={nameRefusal !== null}
              aria-describedby={nameRefusal !== null ? nameMessage : undefined}
              className={FIELD}
            />
          </Field>
          {nameRefusal !== null ? (
            <FieldRefusal id={nameMessage} error={blank ? null : error} message={nameRefusal} />
          ) : null}
        </div>
        <div className="flex flex-col gap-1">
          <Field label="Description">
            <input
              ref={descriptionInput}
              name="description"
              autoComplete="off"
              defaultValue={initial.description}
              aria-invalid={descriptionRefusal !== null}
              aria-describedby={descriptionRefusal !== null ? descriptionMessage : undefined}
              className={FIELD}
            />
          </Field>
          {descriptionRefusal !== null ? (
            <FieldRefusal id={descriptionMessage} error={error} message={descriptionRefusal} />
          ) : null}
        </div>
      </div>
      {error && field === null ? <StateView kind="error" error={error} onRetry={retry} /> : null}
      <div className="flex flex-wrap gap-2">
        <Button ref={submitButton} strong type="submit" waiting={pending}>
          {submitLabel}
        </Button>
        <Button waiting={pending} onClick={onCancel}>
          Cancel
        </Button>
        <Sending pending={pending} />
      </div>
    </form>
  );
}

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : "";
}

export function CreatePanel({
  workspaceId,
  onDone,
  onCancel,
}: {
  workspaceId: string;
  onDone: () => void;
  onCancel: () => void;
}) {
  const queryClient = useQueryClient();
  const create = useMutation({
    mutationKey: projectWriteKey(workspaceId),
    mutationFn: (body: ProjectCreate) => inWorkspace(workspaceId).post("/projects", { body }),
    onSettled: () => refreshProjects(queryClient, workspaceId),
    onSuccess: onDone,
  });

  return (
    <ProjectForm
      heading="New project"
      submitLabel="Create project"
      initial={{ name: "", description: "" }}
      pending={create.isPending}
      error={create.error}
      onSubmit={({ name, description }) =>
        create.mutate({ name, ...(description === "" ? {} : { description }) })
      }
      onCancel={onCancel}
    />
  );
}

/**
 * Asks the server first, and opens the form only on what it answered since the panel
 * opened: a read retried after a failure has no data yet, and the list's row may be old.
 */
export function EditPanel({
  workspaceId,
  project,
  onDone,
  onCancel,
}: {
  workspaceId: string;
  project: Project;
  onDone: () => void;
  onCancel: () => void;
}) {
  const current = useProject(workspaceId, project.id);
  const heading = `Edit ${project.name}`;

  if (!current.isFetchedAfterMount || current.data === undefined) {
    return (
      <section aria-label={heading} className={PANEL}>
        {current.isError ? (
          <StateView kind="error" error={current.error} onRetry={() => current.refetch()} />
        ) : (
          <StateView kind="loading" />
        )}
        <div>
          <Button onClick={onCancel}>Cancel</Button>
        </div>
      </section>
    );
  }

  return (
    <EditForm
      workspaceId={workspaceId}
      heading={heading}
      read={current.data}
      onDone={onDone}
      onCancel={onCancel}
    />
  );
}

function EditForm({
  workspaceId,
  heading,
  read,
  onDone,
  onCancel,
}: {
  workspaceId: string;
  heading: string;
  read: Project;
  onDone: () => void;
  onCancel: () => void;
}) {
  const queryClient = useQueryClient();
  const update = useMutation({
    mutationKey: projectWriteKey(workspaceId),
    mutationFn: (body: ProjectUpdate) =>
      inWorkspace(workspaceId).patch("/projects/{project_id}", {
        path: { project_id: read.id },
        body,
        contentType: "application/merge-patch+json",
      }),
    onSettled: () => refreshProjects(queryClient, workspaceId),
    onSuccess: onDone,
  });

  // What the fields opened with is what "changed" means. A later read, as after a failed
  // save, must not turn a field nobody touched into an edit that reverts another writer.
  const [base] = useState(read);
  const save = ({ name, description }: ProjectFields) => {
    const patch: ProjectUpdate = {};
    if (name !== base.name) {
      patch.name = name;
    }
    const nextDescription = description === "" ? null : description;
    if (nextDescription !== (base.description ?? null)) {
      patch.description = nextDescription;
    }
    if (Object.keys(patch).length === 0) {
      onDone();
      return;
    }
    update.mutate(patch);
  };

  return (
    <ProjectForm
      heading={heading}
      submitLabel="Save project"
      initial={{ name: base.name, description: base.description ?? "" }}
      pending={update.isPending}
      error={update.error}
      onSubmit={save}
      onCancel={onCancel}
    />
  );
}

export function DeletePanel({
  workspaceId,
  project,
  onDone,
  onCancel,
}: {
  workspaceId: string;
  project: Project;
  onDone: () => void;
  onCancel: () => void;
}) {
  const queryClient = useQueryClient();
  const cancelButton = useRef<HTMLButtonElement>(null);
  const deleteButton = useRef<HTMLButtonElement>(null);
  const baseId = useId();
  const remove = useMutation({
    mutationKey: projectWriteKey(workspaceId),
    mutationFn: () =>
      inWorkspace(workspaceId).delete("/projects/{project_id}", {
        path: { project_id: project.id },
      }),
    onSettled: () => refreshProjects(queryClient, workspaceId),
    onSuccess: onDone,
  });

  // The safe choice has the focus: Enter on a panel that just opened deletes nothing. The
  // consequence is described on both buttons, because focus lands on a button, not the panel.
  useEffect(() => {
    cancelButton.current?.focus();
  }, []);

  const headingId = `${baseId}-heading`;
  const consequence = `${baseId}-consequence`;

  return (
    <section aria-labelledby={headingId} className={PANEL}>
      <h2 id={headingId} className="text-heading font-semibold wrap-anywhere">
        Delete {project.name}?
      </h2>
      <p id={consequence} className="max-w-prose">
        The project leaves every list at once and its name is free again. Its runs, payloads and
        feedback are not deleted: they stay readable by run and trace id, outside every project.
      </p>
      {remove.error ? (
        <StateView
          kind="error"
          error={remove.error}
          onRetry={() => {
            deleteButton.current?.focus();
            remove.mutate();
          }}
        />
      ) : null}
      <div className="flex flex-wrap gap-2">
        <Button
          ref={deleteButton}
          strong
          aria-describedby={consequence}
          waiting={remove.isPending}
          onClick={() => remove.mutate()}
        >
          Delete project
        </Button>
        <Button
          ref={cancelButton}
          aria-describedby={consequence}
          waiting={remove.isPending}
          onClick={onCancel}
        >
          Cancel
        </Button>
        <Sending pending={remove.isPending} />
      </div>
    </section>
  );
}
