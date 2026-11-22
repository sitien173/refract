import { Check, Copy } from "lucide-react";
import { type ComponentProps, isValidElement, memo, type ReactNode, useEffect, useRef, useState } from "react";
import ReactMarkdown, { type Components } from "react-markdown";
import remarkGfm from "remark-gfm";
import { Button } from "@/components/ui/button";

/** Longer text is shown as plain text so one huge message cannot stall the dashboard. */
export const MARKDOWN_LIMIT = 50_000;
const COPY_RESET_MS = 2000;

type CopyState = "idle" | "copied" | "failed";
const COPY_LABELS: Record<CopyState, string> = { idle: "Copy code", copied: "Copied", failed: "Copy failed" };

function textOf(node: ReactNode): string {
  if (typeof node === "string" || typeof node === "number") return String(node);
  if (Array.isArray(node)) return node.map(textOf).join("");
  if (isValidElement<{ children?: ReactNode }>(node)) return textOf(node.props.children);
  return "";
}

function CodeBlock({ children, ...props }: ComponentProps<"pre">) {
  const [state, setState] = useState<CopyState>("idle");
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(
    () => () => {
      if (timer.current) clearTimeout(timer.current);
    },
    [],
  );
  const copy = async () => {
    let next: CopyState = "copied";
    try {
      await navigator.clipboard.writeText(textOf(children).replace(/\n$/, ""));
    } catch {
      next = "failed";
    }
    setState(next);
    if (timer.current) clearTimeout(timer.current);
    timer.current = setTimeout(() => setState("idle"), COPY_RESET_MS);
  };
  return (
    <div className="markdown-code">
      <pre {...props}>{children}</pre>
      <Button type="button" variant="secondary" size="sm" className="markdown-copy" aria-label={COPY_LABELS.idle} onClick={copy}>
        {state === "copied" ? <Check aria-hidden="true" /> : <Copy aria-hidden="true" />}
      </Button>
      <span role="status" aria-live="polite" className="sr-only">
        {state === "idle" ? "" : COPY_LABELS[state]}
      </span>
    </div>
  );
}

const COMPONENTS: Components = {
  // The default `urlTransform` turns an unsafe target into an empty href; show that text, not a link.
  a: ({ node: _node, href, children, ...props }) =>
    href ? (
      <a {...props} href={href} target="_blank" rel="noreferrer noopener">
        {children}
      </a>
    ) : (
      <span>{children}</span>
    ),
  // Images would load remote URLs on render, so only the alt text is shown.
  img: ({ alt }) => <span>{alt || "[image]"}</span>,
  pre: ({ node: _node, ...props }) => <CodeBlock {...props} />,
};

const PLUGINS = [remarkGfm];

export type MarkdownProps = { text: string };

/** Safe markdown: raw HTML is never parsed and unsafe URL schemes are dropped by react-markdown's default `urlTransform`. */
export const Markdown = memo(function Markdown({ text }: MarkdownProps) {
  const [raw, setRaw] = useState(false);
  const tooLong = text.length > MARKDOWN_LIMIT;
  if (tooLong) {
    return (
      <div className="flex flex-col gap-2">
        <p role="status" className="callout">
          Shown as plain text because it is longer than {MARKDOWN_LIMIT.toLocaleString("en-US")} characters.
        </p>
        <pre className="font-mono text-xs whitespace-pre-wrap">{text}</pre>
      </div>
    );
  }
  return (
    <div className="flex flex-col gap-2">
      <fieldset aria-label="Markdown view" className="m-0 min-w-0 border-0 p-0 inline-flex w-fit gap-1">
        <Button type="button" variant={raw ? "ghost" : "secondary"} size="sm" aria-pressed={!raw} onClick={() => setRaw(false)}>
          Rendered
        </Button>
        <Button type="button" variant={raw ? "secondary" : "ghost"} size="sm" aria-pressed={raw} onClick={() => setRaw(true)}>
          Raw
        </Button>
      </fieldset>
      {raw ? (
        <pre className="font-mono text-xs whitespace-pre-wrap">{text}</pre>
      ) : (
        <div className="markdown">
          <ReactMarkdown remarkPlugins={PLUGINS} components={COMPONENTS}>
            {text}
          </ReactMarkdown>
        </div>
      )}
    </div>
  );
});
