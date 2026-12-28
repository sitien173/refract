import { useState } from "react";
import { applyThemeChoice, readThemeChoice, type ThemeChoice } from "../lib/theme";

const OPTIONS: { value: ThemeChoice; label: string }[] = [
  { value: "dark", label: "Dark" },
  { value: "light", label: "Light" },
  { value: "system", label: "System" },
];

/** Picks the color theme. Native radios give arrow-key movement. */
export function ThemeControl() {
  const [choice, setChoice] = useState(readThemeChoice);
  return (
    <fieldset className="flex items-center gap-0.5 rounded-md border border-border p-0.5">
      <legend className="sr-only">Theme</legend>
      {OPTIONS.map((option) => (
        <label
          key={option.value}
          className="inline-flex cursor-pointer items-center rounded-sm px-2 py-0.5 text-xs font-medium text-muted-foreground select-none max-sm:min-h-10 hover:text-foreground has-checked:bg-secondary has-checked:text-secondary-foreground has-focus-visible:outline-2 has-focus-visible:outline-ring"
        >
          <input
            type="radio"
            name="theme"
            className="sr-only"
            checked={choice === option.value}
            onChange={() => {
              applyThemeChoice(option.value);
              setChoice(option.value);
            }}
          />
          {option.label}
        </label>
      ))}
    </fieldset>
  );
}
