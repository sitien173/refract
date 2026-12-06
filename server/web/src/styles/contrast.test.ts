import { readFileSync } from "node:fs";
import { expect, it } from "vitest";

const GLOBALS_CSS = readFileSync("src/styles/globals.css", "utf8");
const MIN_TEXT_CONTRAST = 4.5;
const MIN_CONTROL_CONTRAST = 3.0;

function stripComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, "");
}

function extractBlock(source: string, headerPattern: RegExp): string | null {
  const match = headerPattern.exec(source);
  if (!match) return null;
  const openIndex = match.index + match[0].length - 1;
  let depth = 0;
  for (let i = openIndex; i < source.length; i += 1) {
    if (source[i] === "{") depth += 1;
    else if (source[i] === "}") {
      depth -= 1;
      if (depth === 0) return source.slice(openIndex + 1, i);
    }
  }
  return null;
}

function parseDeclarations(block: string): Record<string, string> {
  const declarations: Record<string, string> = {};
  for (const statement of block.split(";")) {
    const trimmed = statement.trim();
    if (!trimmed) continue;
    const colon = trimmed.indexOf(":");
    if (colon === -1) continue;
    const prop = trimmed.slice(0, colon).trim();
    const value = trimmed.slice(colon + 1).trim();
    if (prop && value) declarations[prop] = value;
  }
  return declarations;
}

function parseHexColor(hex: string): [number, number, number] {
  const match = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i.exec(hex.trim());
  if (!match) throw new Error(`Expected hex color, got: ${hex}`);
  const digits = match[1].length === 3 ? match[1].replace(/./g, (ch) => ch + ch) : match[1];
  return [Number.parseInt(digits.slice(0, 2), 16), Number.parseInt(digits.slice(2, 4), 16), Number.parseInt(digits.slice(4, 6), 16)];
}

function relativeLuminance([r, g, b]: [number, number, number]): number {
  const linearize = (channel: number) => {
    const srgb = channel / 255;
    return srgb <= 0.04045 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b);
}

function contrastRatio(foregroundHex: string, backgroundHex: string): number {
  const l1 = relativeLuminance(parseHexColor(foregroundHex));
  const l2 = relativeLuminance(parseHexColor(backgroundHex));
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

const CLEAN_CSS = stripComments(GLOBALS_CSS);

const REQUIRED_COLOR_TOKENS = [
  "--color-background",
  "--color-foreground",
  "--color-card",
  "--color-card-foreground",
  "--color-popover",
  "--color-popover-foreground",
  "--color-muted",
  "--color-muted-foreground",
  "--color-secondary",
  "--color-secondary-foreground",
  "--color-accent",
  "--color-accent-foreground",
  "--color-primary",
  "--color-primary-hover",
  "--color-primary-foreground",
  "--color-destructive",
  "--color-destructive-foreground",
  "--color-warning-surface",
  "--color-warning-foreground",
  "--color-error-surface",
  "--color-error-foreground",
  "--color-status-running",
  "--color-status-succeeded",
  "--color-status-failed",
  "--color-status-warning",
  "--color-status-neutral",
  "--color-border",
  "--color-divider",
  "--color-input",
  "--color-ring",
  "--color-scrim",
] as const;

const TEXT_PAIRS: readonly (readonly [string, string])[] = [
  ["--foreground", "--background"],
  ["--foreground", "--muted"],
  ["--card-foreground", "--card"],
  ["--popover-foreground", "--popover"],
  ["--muted-foreground", "--background"],
  ["--muted-foreground", "--card"],
  ["--muted-foreground", "--popover"],
  ["--muted-foreground", "--muted"],
  ["--muted-foreground", "--secondary"],
  ["--muted-foreground", "--accent"],
  ["--secondary-foreground", "--secondary"],
  ["--accent-foreground", "--accent"],
  ["--primary-foreground", "--primary"],
  ["--primary-foreground", "--primary-hover"],
  ["--destructive-foreground", "--destructive"],
  ["--warning-foreground", "--warning-surface"],
  ["--error-foreground", "--error-surface"],
  ["--status-running", "--card"],
  ["--status-running", "--background"],
  ["--status-succeeded", "--card"],
  ["--status-succeeded", "--background"],
  ["--status-failed", "--card"],
  ["--status-failed", "--background"],
  ["--status-warning", "--card"],
  ["--status-warning", "--background"],
  ["--status-neutral", "--card"],
  ["--status-neutral", "--background"],
];

const CONTROL_PAIRS: readonly (readonly [string, string])[] = [
  ["--primary", "--background"],
  ["--primary", "--card"],
  ["--destructive", "--background"],
  ["--destructive", "--card"],
  ["--ring", "--background"],
  ["--ring", "--card"],
  ["--input", "--background"],
  ["--input", "--card"],
  ["--border", "--background"],
  ["--border", "--card"],
];

function collectContrastFailures(themeName: string, tokens: Record<string, string>): string[] {
  const failures: string[] = [];
  for (const [fg, bg] of TEXT_PAIRS) {
    const fgValue = tokens[fg];
    const bgValue = tokens[bg];
    if (!fgValue || !bgValue) {
      failures.push(`${themeName} text ${fg} on ${bg}: missing token`);
      continue;
    }
    const ratio = contrastRatio(fgValue, bgValue);
    if (ratio < MIN_TEXT_CONTRAST) {
      failures.push(`${themeName} text ${fg} (${fgValue}) on ${bg} (${bgValue}): ${ratio.toFixed(2)}:1 < ${MIN_TEXT_CONTRAST}:1`);
    }
  }
  for (const [control, surface] of CONTROL_PAIRS) {
    const controlValue = tokens[control];
    const surfaceValue = tokens[surface];
    if (!controlValue || !surfaceValue) {
      failures.push(`${themeName} control ${control} on ${surface}: missing token`);
      continue;
    }
    const ratio = contrastRatio(controlValue, surfaceValue);
    if (ratio < MIN_CONTROL_CONTRAST) {
      failures.push(`${themeName} control ${control} (${controlValue}) on ${surface} (${surfaceValue}): ${ratio.toFixed(2)}:1 < ${MIN_CONTROL_CONTRAST}:1`);
    }
  }
  return failures;
}

it("computes WCAG 2.1 contrast ratios accurately", () => {
  expect(contrastRatio("#000000", "#ffffff")).toBeCloseTo(21, 5);
  expect(contrastRatio("#1d1d1f", "#1d1d1f")).toBeCloseTo(1, 5);
  expect(contrastRatio("#767676", "#ffffff")).toBeGreaterThanOrEqual(4.5);
  expect(contrastRatio("#777777", "#ffffff")).toBeLessThan(4.5);
});

it("defines light, explicit dark, and prefers-color-scheme dark theme blocks with color-scheme", () => {
  const lightBlock = extractBlock(CLEAN_CSS, /(?:^|\n)\s*:root\s*\{/);
  const darkBlock = extractBlock(CLEAN_CSS, /:root\[data-theme="dark"\]\s*\{/);
  const mediaBlock = extractBlock(CLEAN_CSS, /@media\s*\(\s*prefers-color-scheme\s*:\s*dark\s*\)\s*\{/);
  const systemDarkBlock = mediaBlock ? extractBlock(mediaBlock, /:root:not\(\[data-theme="light"\]\)\s*\{/) : null;

  expect(lightBlock).not.toBeNull();
  expect(darkBlock).not.toBeNull();
  expect(systemDarkBlock).not.toBeNull();

  const light = parseDeclarations(lightBlock ?? "");
  const dark = parseDeclarations(darkBlock ?? "");
  const systemDark = parseDeclarations(systemDarkBlock ?? "");

  expect(light["color-scheme"]).toBe("light");
  expect(dark["color-scheme"]).toBe("dark");
  expect(systemDark["color-scheme"]).toBe("dark");
  expect(systemDark).toEqual(dark);
});

it("maps every color token in @theme inline to raw light and dark CSS variables", () => {
  const themeInlineBlock = extractBlock(CLEAN_CSS, /@theme\s+inline\s*\{/);
  const lightBlock = extractBlock(CLEAN_CSS, /(?:^|\n)\s*:root\s*\{/);
  const darkBlock = extractBlock(CLEAN_CSS, /:root\[data-theme="dark"\]\s*\{/);

  expect(themeInlineBlock).not.toBeNull();
  const mapped = parseDeclarations(themeInlineBlock ?? "");
  const light = parseDeclarations(lightBlock ?? "");
  const dark = parseDeclarations(darkBlock ?? "");

  for (const token of REQUIRED_COLOR_TOKENS) {
    const ref = mapped[token];
    expect(ref, `${token} missing from @theme inline`).toMatch(/^var\(--[a-z0-9-]+\)$/);
    const rawVar = ref.slice(4, -1);
    expect(light[rawVar], `${rawVar} missing from :root`).toBeTruthy();
    expect(dark[rawVar], `${rawVar} missing from :root[data-theme="dark"]`).toBeTruthy();
  }
});

it("meets WCAG AA contrast for every text and control pair in the light theme", () => {
  const lightBlock = extractBlock(CLEAN_CSS, /(?:^|\n)\s*:root\s*\{/);
  expect(lightBlock).not.toBeNull();
  const light = parseDeclarations(lightBlock ?? "");
  expect(collectContrastFailures("light", light)).toEqual([]);
});

it("meets WCAG AA contrast for every text and control pair in the dark theme", () => {
  const darkBlock = extractBlock(CLEAN_CSS, /:root\[data-theme="dark"\]\s*\{/);
  expect(darkBlock).not.toBeNull();
  const dark = parseDeclarations(darkBlock ?? "");
  expect(collectContrastFailures("dark", dark)).toEqual([]);
});

it("preserves prefers-reduced-motion rules", () => {
  const reducedMotionBlocks = CLEAN_CSS.match(/@media\s*\(\s*prefers-reduced-motion\s*:\s*reduce\s*\)/g) ?? [];
  expect(reducedMotionBlocks).toHaveLength(3);
});

it("keeps decorative --divider out of the 3:1 control check and documents prefers-color-scheme parity", () => {
  expect(CONTROL_PAIRS.some(([token]) => token === "--divider")).toBe(false);
  const mediaIndex = GLOBALS_CSS.indexOf("@media (prefers-color-scheme: dark)");
  expect(mediaIndex).toBeGreaterThan(0);
  const preceding = GLOBALS_CSS.slice(Math.max(0, mediaIndex - 240), mediaIndex);
  expect(preceding).toMatch(/\/\*[\s\S]*:root\[data-theme="dark"\][\s\S]*contrast\.test\.ts[\s\S]*\*\//);
});
