import {
  type ReactNode,
  type RefObject,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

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

/** Where the keyboard goes when Try again goes away: docs/ui.md section 2.6. */
export type FocusAfter = () => HTMLElement | null;

type RetryFocus = {
  onRetry?: () => void;
  /** Try again goes away once pressed, so focus moves here first: section 2.6. */
  focusOnRetry?: RefObject<HTMLElement | null>;
  focusAfter?: FocusAfter;
};

function retryFrom({ onRetry, focusOnRetry }: RetryFocus) {
  return (
    onRetry &&
    (() => {
      focusOnRetry?.current?.focus();
      onRetry();
    })
  );
}

/**
 * For a Try again that goes away once its read succeeds. A layout cleanup still sees the
 * button in the page, and a passive one runs once the new page is there: if the keyboard
 * was on the button it goes to `focusAfter`, and to the page's title without one.
 */
function useTryAgainFocus(focusAfter: FocusAfter | undefined) {
  const button = useRef<HTMLButtonElement>(null);
  const held = useRef(false);
  const target = useRef(focusAfter);
  useEffect(() => {
    target.current = focusAfter;
  });
  useLayoutEffect(() => {
    const node = button.current;
    return () => {
      held.current = node !== null && document.activeElement === node;
    };
  });
  useEffect(() => {
    return () => {
      if (held.current && document.activeElement === document.body) {
        (target.current?.() ?? document.querySelector<HTMLElement>("main h1"))?.focus();
      }
    };
  }, []);
  return button;
}

function Failure({ error, ...retry }: RetryFocus & { error: unknown }) {
  const { title, message, requestId, canRetry } = describeError(error);
  const button = useTryAgainFocus(retry.focusAfter);
  const onRetry = retryFrom(retry);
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
          <Button ref={button} strong onClick={onRetry} className="-ml-2.5">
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
  | ({ kind: "error"; error: unknown } & RetryFocus);

/** Every screen's loading, empty and error state. docs/ui.md section 6. */
export function StateView(props: StateViewProps) {
  switch (props.kind) {
    case "loading":
      return <Loading label={props.label ?? "Loading ..."} />;
    case "error":
      return (
        <Failure
          error={props.error}
          onRetry={props.onRetry}
          focusOnRetry={props.focusOnRetry}
          focusAfter={props.focusAfter}
        />
      );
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
export function StaleNote({ error, ...retry }: RetryFocus & { error: unknown }) {
  const { title, requestId, canRetry } = describeError(error);
  const button = useTryAgainFocus(retry.focusAfter);
  const onRetry = retryFrom(retry);
  return (
    <div role="alert" className="flex flex-wrap items-center gap-2 px-5 text-muted">
      <span className="font-medium text-accent">{title}.</span>
      <span>What is shown may be out of date.</span>
      {requestId ? (
        <span className="min-w-0 wrap-anywhere">
          Request id <MonoValue>{requestId}</MonoValue>
        </span>
      ) : null}
      {canRetry && onRetry ? (
        <Button ref={button} onClick={onRetry}>
          Try again
        </Button>
      ) : null}
    </div>
  );
}
