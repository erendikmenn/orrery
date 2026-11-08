import { type ReactNode, useEffect } from "react";

type PageHeaderProps = {
  title: string;
  /** What comes before the title, such as a way back. */
  before?: ReactNode;
  /**
   * A word that needs a look, in accent, beside the title. Pass "" while there is none on
   * a page where one can appear: a live region only speaks when its text changes.
   */
  attention?: string;
  /** What sits at the right end, usually the search input. */
  children?: ReactNode;
};

export function useDocumentTitle(title: string): void {
  useEffect(() => {
    document.title = `${title} - orrery`;
  }, [title]);
}

export function PageHeader({ before, title, attention, children }: PageHeaderProps) {
  useDocumentTitle(title);
  return (
    <header className="flex flex-wrap items-center gap-2.5 border-b border-line px-5 py-3">
      {before}
      <h1
        tabIndex={-1}
        className="min-h-11 min-w-0 content-center text-title font-semibold wrap-anywhere"
      >
        {title}
      </h1>
      {attention === undefined ? null : (
        <output className="font-medium text-accent empty:-mr-2.5">{attention}</output>
      )}
      {children}
    </header>
  );
}
