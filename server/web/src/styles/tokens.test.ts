import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { describe, expect, it } from "vitest";
import { contrastRatio } from "../lib/contrast";

const css = readFileSync(resolve(process.cwd(), "src/styles/globals.css"), "utf8");

function colorsIn(selector: RegExp): Record<string, string> {
  const body = selector.exec(css)?.[1] ?? "";
  return Object.fromEntries([...body.matchAll(/--color-([a-z-]+):\s*(#[0-9a-f]{6})\s*;/gi)].map((m) => [m[1], m[2]]));
}

const dark = colorsIn(/@theme\s*\{([^}]*)\}/);
const light = colorsIn(/:root\[data-theme="light"\]\s*\{([^}]*)\}/);

const SURFACES = ["background", "sidebar", "card", "popover", "muted", "secondary", "accent", "selected"];
/** Each text token with the surfaces it is written on. */
const TEXT: [string, string[]][] = [
  ["foreground", SURFACES],
  ["muted-foreground", SURFACES],
  ["primary", SURFACES],
  ["destructive", SURFACES],
  ["success", ["background", "sidebar", "card", "popover"]],
  ["warning", ["background", "sidebar", "card", "popover"]],
  ["card-foreground", ["card"]],
  ["popover-foreground", ["popover"]],
  ["secondary-foreground", ["secondary"]],
  ["accent-foreground", ["accent"]],
  ["primary-foreground", ["primary", "primary-hover"]],
  ["destructive-foreground", ["destructive"]],
  ["background", ["foreground"]],
  ["warning-foreground", ["warning-surface"]],
  ["warning", ["warning-surface"]],
  ["error-foreground", ["error-surface"]],
  ["destructive", ["error-surface"]],
];

/** The opaque color of `tint` at 12% over `surface`, as the 12% badge classes paint it. */
function tint(tintColor: string, surface: string): string {
  const channels = [1, 3, 5].map((i) => Math.round(0.12 * Number.parseInt(tintColor.slice(i, i + 2), 16) + 0.88 * Number.parseInt(surface.slice(i, i + 2), 16)));
  return `#${channels.map((c) => c.toString(16).padStart(2, "0")).join("")}`;
}

it("keeps text inputs at 16px below 640px, so iOS does not zoom on focus", () => {
  expect(css).toMatch(/@media \(max-width: 639\.98px\)\s*\{\s*input,\s*textarea,\s*select,\s*\[data-slot="select-trigger"\]\s*\{\s*font-size: 16px;/);
});

describe.each([
  ["dark", dark],
  ["light", light],
])("%s color tokens", (_name, colors) => {
  const color = (token: string) => {
    expect(colors[token], `--color-${token}`).toBeDefined();
    return colors[token];
  };

  it("reaches 4.5:1 for every text token on each of its surfaces", () => {
    const failures = TEXT.flatMap(([text, surfaces]) =>
      surfaces.flatMap((surface) => {
        const ratio = contrastRatio(color(text), color(surface));
        return ratio >= 4.5 ? [] : [`${text} on ${surface}: ${ratio.toFixed(2)}`];
      }),
    );
    expect(failures).toEqual([]);
  });

  it("reaches 4.5:1 for success and primary text on their 12% tint badges over each surface", () => {
    const failures = ["success", "primary"].flatMap((tone) =>
      SURFACES.flatMap((surface) => {
        const ratio = contrastRatio(color(tone), tint(color(tone), color(surface)));
        return ratio >= 4.5 ? [] : [`${tone} on ${tone}/12 over ${surface}: ${ratio.toFixed(2)}`];
      }),
    );
    expect(failures).toEqual([]);
  });

  it("reaches 3:1 for the input border on each surface", () => {
    const failures = SURFACES.flatMap((surface) => {
      const ratio = contrastRatio(color("input"), color(surface));
      return ratio >= 3 ? [] : [`input on ${surface}: ${ratio.toFixed(2)}`];
    });
    expect(failures).toEqual([]);
  });
});
