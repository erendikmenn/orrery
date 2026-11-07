import { useRouter } from "@tanstack/react-router";
import { useEffect } from "react";

/** The heading of the page on screen, else its main landmark. */
export function focusPage(): void {
  const main = document.querySelector("main");
  const target = main?.querySelector("h1") ?? main;
  target?.focus();
}

/**
 * A new page replaces the element that had the focus, which would leave it on the body
 * with nothing said to a screen reader. So a change of path moves it to the new heading.
 * Opening the app is not such a change, however many redirects it takes: the browser's
 * own starting point stays until the first click or key.
 */
export function useRouteFocus(): void {
  const router = useRouter();

  useEffect(() => {
    let used = false;
    const markUsed = () => {
      used = true;
    };
    window.addEventListener("click", markUsed, true);
    window.addEventListener("keydown", markUsed, true);
    const stop = router.subscribe("onRendered", ({ pathChanged }) => {
      if (used && pathChanged) {
        focusPage();
      }
    });
    return () => {
      window.removeEventListener("click", markUsed, true);
      window.removeEventListener("keydown", markUsed, true);
      stop();
    };
  }, [router]);
}
