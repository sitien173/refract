import { type FormEvent, useId, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { DashboardApiError, type SessionAsk, type SessionAskAnswer, type SessionAskAnswerBody } from "../api";
import { pathFolderName } from "../lib/jobs";

export type SessionAskCardProps = {
  ask: SessionAsk;
  /** Sends the answer. A rejection with status 409 means the other side answered first. */
  onSubmit: (body: SessionAskAnswerBody) => Promise<unknown>;
  /** Text such as "closes in 8m 12s", shown in the header. */
  closesIn?: string | null;
};

export const SESSION_CLOSE_HINT = "The question times out at this time. It closes sooner if the session stops waiting or gets an answer in another place.";

const EMPTY_ANSWER: SessionAskAnswer = { labels: [], other: "" };

const isAnswered = (answer: SessionAskAnswer | undefined) => Boolean(answer && (answer.labels.length > 0 || (answer.other ?? "").trim()));

export function SessionAskCard({ ask, onSubmit, closesIn }: SessionAskCardProps) {
  const headingId = useId();
  const nameBase = useId();
  const [answers, setAnswers] = useState<Map<string, SessionAskAnswer>>(() => new Map());
  const [reply, setReply] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [closed, setClosed] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const isReply = ask.kind === "reply";
  const isPermission = ask.kind === "permission";
  const ready = isReply ? reply.trim() !== "" : ask.questions.every((q) => isAnswered(answers.get(q.question)));

  const update = (question: string, next: SessionAskAnswer) => setAnswers((prev) => new Map(prev).set(question, next));

  const send = async (body: SessionAskAnswerBody) => {
    if (submitting || closed) return;
    setSubmitting(true);
    setError(null);
    try {
      await onSubmit(body);
    } catch (err) {
      if (err instanceof DashboardApiError && err.status === 409) setClosed(true);
      else setError(err instanceof Error ? err.message : "The answer was not sent");
    } finally {
      setSubmitting(false);
    }
  };

  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (!ready || isPermission) return;
    void send(
      isReply
        ? { reply }
        : {
            answers: Object.fromEntries(
              ask.questions.map((q) => [q.question, { labels: answers.get(q.question)?.labels ?? [], other: (answers.get(q.question)?.other ?? "").trim() }]),
            ),
          },
    );
  };

  const folder = ask.cwd ? pathFolderName(ask.cwd) : "";

  return (
    <article aria-labelledby={headingId} className="max-w-[720px] rounded-md bg-warning-surface p-3 text-sm text-warning-foreground ring-1 ring-warning/25">
      <form onSubmit={submit} className="flex flex-col gap-3">
        <div className="flex items-center justify-between gap-2">
          <h3 id={headingId} className="text-xs font-semibold uppercase tracking-wide">
            {isPermission ? "Permission request" : isReply ? "Session waiting" : "Session question"}
          </h3>
          <div className="flex min-w-0 items-center gap-2">
            {folder && (
              <span title={ask.cwd} className="truncate font-mono text-xs opacity-85">
                {folder}
              </span>
            )}
            {closesIn && (
              <span title={SESSION_CLOSE_HINT} className="shrink-0 text-xs font-medium tabular-nums">
                {closesIn}
              </span>
            )}
          </div>
        </div>

        {isPermission ? (
          <>
            <p className="break-words font-medium text-foreground">{ask.tool_name}</p>
            <p className="whitespace-pre-wrap break-words text-foreground">{ask.description}</p>
            <pre className="whitespace-pre-wrap break-words text-foreground">{ask.input_preview}</pre>
          </>
        ) : isReply ? (
          <>
            <p className="whitespace-pre-wrap break-words font-medium text-foreground">{ask.message}</p>
            <label className="flex flex-col gap-1 text-xs font-medium text-foreground">
              Reply
              <textarea
                value={reply}
                onChange={(e) => setReply(e.target.value)}
                disabled={closed}
                rows={3}
                className="w-full min-w-0 rounded-md border border-input bg-card px-3 py-2 text-sm font-normal text-foreground max-sm:text-base disabled:opacity-50"
              />
            </label>
          </>
        ) : (
          ask.questions.map((q, index) => {
            const answer = answers.get(q.question) ?? EMPTY_ANSWER;
            const multi = Boolean(q.multiSelect);
            const name = `${nameBase}-${index}`;
            return (
              <fieldset key={q.question} disabled={closed} className="flex min-w-0 flex-col gap-1.5">
                <legend className="mb-1 font-medium text-foreground">
                  {q.header ? <span className="mr-1.5 rounded bg-card px-1.5 py-0.5 text-xs font-semibold">{q.header}</span> : null}
                  <span className="whitespace-pre-wrap break-words">{q.question}</span>
                </legend>
                {q.options.map((option) => (
                  <label key={option.label} className="flex items-start gap-2 text-foreground">
                    <input
                      type={multi ? "checkbox" : "radio"}
                      name={name}
                      checked={answer.labels.includes(option.label)}
                      onChange={(e) => {
                        if (multi) update(q.question, { ...answer, labels: e.target.checked ? [...answer.labels, option.label] : answer.labels.filter((l) => l !== option.label) });
                        else update(q.question, { labels: [option.label], other: "" });
                      }}
                      className="mt-0.5 size-4 shrink-0"
                    />
                    <span className="min-w-0 break-words">
                      <span className="font-medium">{option.label}</span>
                      {option.description ? <span className="block text-xs text-muted-foreground">{option.description}</span> : null}
                    </span>
                  </label>
                ))}
                <Input
                  aria-label={`Other answer for ${q.question}`}
                  placeholder="Other"
                  value={answer.other ?? ""}
                  onChange={(e) => update(q.question, { labels: multi ? answer.labels : [], other: e.target.value })}
                />
              </fieldset>
            );
          })
        )}

        {closed && (
          <p role="status" className="font-medium text-foreground">
            Answered elsewhere
          </p>
        )}
        {error && (
          <p role="alert" className="text-error-foreground">
            {error}
          </p>
        )}
        <div className="flex gap-2">
          {isPermission ? (
            <>
              <Button type="button" size="sm" disabled={submitting || closed} onClick={() => void send({ verdict: "allow" })}>
                Allow
              </Button>
              <Button type="button" size="sm" disabled={submitting || closed} onClick={() => void send({ verdict: "deny" })}>
                Deny
              </Button>
            </>
          ) : (
            <Button type="submit" size="sm" disabled={!ready || submitting || closed}>
              Submit
            </Button>
          )}
        </div>
      </form>
    </article>
  );
}
