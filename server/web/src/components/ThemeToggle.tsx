import { Monitor, Moon, Sun } from "lucide-react";
import { cn } from "@/lib/utils";
import { type ThemePreference, type ThemeStorage, useTheme } from "../lib/theme";

export type ThemeToggleProps = {
  storage?: ThemeStorage | null;
  root?: HTMLElement | null;
  className?: string;
};

const OPTIONS = [
  { value: "light", label: "Light", Icon: Sun },
  { value: "dark", label: "Dark", Icon: Moon },
  { value: "system", label: "System", Icon: Monitor },
] as const satisfies readonly { value: ThemePreference; label: string; Icon: typeof Sun }[];

export function ThemeToggle({ storage, root, className }: ThemeToggleProps) {
  const { theme: preference, setTheme: select } = useTheme({ storage, root });

  return (
    <fieldset aria-label="Theme" className={cn("m-0 min-w-0 border-0 inline-flex items-center gap-1 rounded-md bg-secondary p-1", className)}>
      {OPTIONS.map(({ value, label, Icon }) => {
        const active = preference === value;
        return (
          <button
            key={value}
            type="button"
            aria-pressed={active}
            onClick={() => select(value)}
            className={cn(
              "inline-flex h-7 items-center justify-center gap-1.5 rounded-sm px-2.5 text-sm font-medium transition-colors select-none",
              active ? "bg-card text-foreground shadow-card" : "text-muted-foreground hover:text-foreground",
            )}
          >
            <Icon aria-hidden="true" className="size-3.5 shrink-0" />
            <span>{label}</span>
          </button>
        );
      })}
    </fieldset>
  );
}
