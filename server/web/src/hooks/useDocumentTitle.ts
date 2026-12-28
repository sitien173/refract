import { useEffect } from "react";

/** Puts the number of waiting items in the browser tab title. */
export function useDocumentTitle(count: number): void {
  useEffect(() => {
    const original = document.title;
    return () => {
      document.title = original;
    };
  }, []);
  useEffect(() => {
    document.title = count > 0 ? `(${count}) Refract` : "Refract dashboard";
  }, [count]);
}
