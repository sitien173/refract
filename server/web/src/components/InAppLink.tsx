import type { ReactNode } from "react";
import { cn } from "@/lib/utils";

/** A link that navigates inside the app on a plain click; modified and middle clicks stay with the browser. */
export function InAppLink({
  href,
  onNavigate,
  className,
  children,
  "aria-label": ariaLabel,
}: {
  href: string;
  onNavigate: (path: string) => void;
  children: ReactNode;
  className?: string;
  "aria-label"?: string;
}) {
  return (
    <a
      href={href}
      aria-label={ariaLabel}
      className={cn(className ?? "font-medium underline-offset-4 hover:underline")}
      onClick={(e) => {
        if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
        e.preventDefault();
        onNavigate(href);
      }}
    >
      {children}
    </a>
  );
}
