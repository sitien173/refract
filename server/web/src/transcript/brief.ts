export const BRIEF_LIMIT = 80;
const BRIEF_KEYS = ["description", "command", "file_path", "path", "pattern", "url", "query"] as const;

export const clip = (text: string) => {
  const line = (text.split("\n")[0] ?? "").trim();
  return line.length > BRIEF_LIMIT ? `${line.slice(0, BRIEF_LIMIT)}…` : line;
};

/** A short activity or path for a tool; never the whole raw command. */
export function brief(input: unknown): string {
  if (typeof input === "string") return clip(input);
  if (input && typeof input === "object") {
    for (const key of BRIEF_KEYS) {
      const value = (input as Record<string, unknown>)[key];
      if (typeof value === "string" && value) return clip(value);
    }
  }
  return "";
}
