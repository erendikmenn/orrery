import { type ReactNode, useEffect, useState } from "react";

import { describeError } from "../api/errors.ts";
import { Button } from "./button.tsx";
import { OrbitMark } from "./logo.tsx";
import { MonoValue } from "./values.tsx";

const STILL_WORKING_AFTER_MS = 5000;

function Loading({ label }: { label: string }) {
  const [stillWorking, setStillWorking] = useState(false);
  useEffect(() => {
    const timer = setTimeout(() => setStillWorking(true), STILL_WORKING_AFTER_MS);
    return () => clearTimeout(timer);
  }, []);
  return (
    <output className="flex items-center gap-2 p-5 text-muted">
      <OrbitMark moving />
      <span>{label}</span>
      {stillWorking ? <span>Still working</span> : null}
    </output>
  );
}

function Failure({ error, onRetry }: { error: unknown; onRetry?: () => void }) {
  const { title, message, requestId, canRetry } = describeError(error);
  return (
    <div role="alert" className="flex max-w-prose flex-col gap-1 p-5">
      <p className="font-medium text-accent">{title}</p>
      <p>{message}</p>
      {requestId ? (
        <p className="text-muted">
          Request id <MonoValue>{requestId}</MonoValue>
        </p>
      ) : null}
      {canRetry && onRetry ? (
        <div>
          <Button strong onClick={onRetry} className="-ml-2.5">
            Try again
          </Button>
        </div>
      ) : null}
    </div>
  );
}

export type StateViewProps =
  | { kind: "loading"; label?: string }
  | { kind: "empty"; title: string; children?: ReactNode }
  | { kind: "error"; error: unknown; onRetry?: () => void };

/** Every screen's loading, empty and error state. docs/ui.md section 6. */
export function StateView(props: StateViewProps) {
  switch (props.kind) {
    case "loading":
      return <Loading label={props.label ?? "Loading ..."} />;
    case "error":
      return <Failure error={props.error} onRetry={props.onRetry} />;
    case "empty":
      return (
        <div className="flex max-w-prose flex-col gap-1 p-5">
          <p className="font-medium">{props.title}</p>
          {props.children ? <div className="text-muted">{props.children}</div> : null}
        </div>
      );
  }
}

/** The line beside data that stayed on screen after a refresh failed. */
export function StaleNote({ error, onRetry }: { error: unknown; onRetry?: () => void }) {
  const { title, requestId, canRetry } = describeError(error);
  return (
    <div role="alert" className="flex flex-wrap items-center gap-2 px-5 text-muted">
      <span className="font-medium text-accent">{title}.</span>
      <span>What is shown may be out of date.</span>
      {requestId ? (
        <span className="min-w-0 wrap-anywhere">
          Request id <MonoValue>{requestId}</MonoValue>
        </span>
      ) : null}
      {canRetry && onRetry ? <Button onClick={onRetry}>Try again</Button> : null}
    </div>
  );
}
