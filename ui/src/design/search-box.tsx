import { type Ref, useEffect, useRef, useState } from "react";

import { useDebounced } from "./use-debounced.ts";

const SEARCH_DELAY_MS = 300;

/** The search input of a page header. What it holds lives in the URL. */
export function SearchBox({
  label,
  value,
  onSearch,
  inputRef,
  list,
}: {
  label: string;
  value: string | undefined;
  onSearch: (text: string | undefined) => void;
  /** The input, which takes focus when a control that cleared it goes away. */
  inputRef?: Ref<HTMLInputElement>;
  /** The id of a datalist of suggestions. */
  list?: string;
}) {
  const [text, setText] = useState(value ?? "");
  const settled = useDebounced(text.trim(), SEARCH_DELAY_MS);
  const sent = useRef(value ?? "");

  useEffect(() => {
    if (settled !== sent.current) {
      sent.current = settled;
      onSearch(settled || undefined);
    }
  }, [settled, onSearch]);

  // The URL can change from elsewhere: Clear filters, or the back button.
  useEffect(() => {
    if ((value ?? "") !== sent.current) {
      sent.current = value ?? "";
      setText(value ?? "");
    }
  }, [value]);

  return (
    <label className="ml-auto flex min-w-45 flex-[0_1_280px] items-center">
      <span className="sr-only">{label}</span>
      <input
        ref={inputRef}
        type="search"
        list={list}
        placeholder={label}
        value={text}
        onChange={(event) => setText(event.target.value)}
        className="h-11 w-full rounded-md border border-muted bg-panel px-3 text-ink"
      />
    </label>
  );
}
