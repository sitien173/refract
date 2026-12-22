import { useEffect, useState } from "react";
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
  AlertDialogTrigger,
} from "@/components/ui/alert-dialog";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogFooter, DialogHeader, DialogTitle, DialogTrigger } from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { isTerminalJobState } from "../api";
import { retryLabel } from "../lib/jobs";
import { useJobDetailContext } from "./job/JobDetailContext";

type JobActionsProps = {
  jobId?: string;
  pendingQuestion: { question_id: string; text: string } | null;
  busy: boolean;
  state?: string | null;
  dismissed?: boolean | null;
  /** True for a host sub-agent job; defaults to the value from the enclosing JobDetail. */
  host?: boolean | null;
  onCancel: () => void | Promise<void>;
  onRetry: () => void | Promise<void>;
  onAnswer: (questionId: string, answer: string) => void | Promise<void>;
  onDismiss?: (dismissed: boolean) => void | Promise<void>;
};

const DISMISSIBLE_STATES = new Set(["failed", "cancelled", "interrupted"]);

const HOST_JOB_NOTE = "The Coordinator session manages this host sub-agent job, so it cannot be cancelled or retried here.";

export function JobActions({ jobId, pendingQuestion, busy, state, dismissed, host, onCancel, onRetry, onAnswer, onDismiss }: JobActionsProps) {
  const context = useJobDetailContext();
  const isHost = Boolean(host ?? context?.host);
  const [answerOpen, setAnswerOpen] = useState(false);
  const [answer, setAnswer] = useState("");
  const [answerError, setAnswerError] = useState("");

  // Drafts belong to one job; switching jobs starts clean.
  // biome-ignore lint/correctness/useExhaustiveDependencies: jobId is the reset trigger; the effect body deliberately does not read it.
  useEffect(() => {
    setAnswer("");
    setAnswerError("");
    setAnswerOpen(false);
  }, [jobId]);

  // The server rejects cancel and retry for host jobs, so neither button appears for them.
  const canCancel = !isHost && (state === "queued" || state === "running");
  const canRetry = !isHost && isTerminalJobState(state);
  const canDismiss = state != null && DISMISSIBLE_STATES.has(state);

  const changeAnswerOpen = (open: boolean) => {
    if (open) setAnswerError("");
    setAnswerOpen(open);
  };

  // A rejected answer keeps the dialog open and the draft intact.
  const submitAnswer = async (questionId: string) => {
    setAnswerError("");
    try {
      await onAnswer(questionId, answer);
      setAnswer("");
      setAnswerOpen(false);
    } catch (error) {
      setAnswerError(error instanceof Error ? error.message : "Unable to send answer");
    }
  };

  return (
    <div className="flex flex-wrap items-center gap-2">
      {isHost && <p className="max-w-prose text-sm">{HOST_JOB_NOTE}</p>}

      {canCancel && (
        <AlertDialog>
          <AlertDialogTrigger render={<Button variant="destructive" disabled={busy} />}>Cancel job</AlertDialogTrigger>
          <AlertDialogContent>
            <AlertDialogHeader>
              <AlertDialogTitle>Cancel this job?</AlertDialogTitle>
              <AlertDialogDescription>{state === "queued" ? "The queued job will not start." : "A running job may take time to stop."}</AlertDialogDescription>
            </AlertDialogHeader>
            <AlertDialogFooter>
              <AlertDialogCancel render={<Button variant="secondary" disabled={busy} />}>Keep job</AlertDialogCancel>
              <AlertDialogAction render={<Button disabled={busy} onClick={onCancel} />}>Confirm cancellation</AlertDialogAction>
            </AlertDialogFooter>
          </AlertDialogContent>
        </AlertDialog>
      )}

      {canRetry && (
        <Button variant="secondary" disabled={busy} onClick={onRetry}>
          {retryLabel(state)}
        </Button>
      )}

      {canDismiss && (
        <Button variant="secondary" disabled={busy} onClick={() => onDismiss?.(!dismissed)}>
          {dismissed ? "Undismiss" : "Dismiss"}
        </Button>
      )}

      {pendingQuestion && (
        <Dialog open={answerOpen} onOpenChange={changeAnswerOpen}>
          <DialogTrigger render={<Button disabled={busy} />}>Answer question</DialogTrigger>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Answer question</DialogTitle>
            </DialogHeader>
            <p className="text-sm break-words">{pendingQuestion.text}</p>
            <label className="text-sm font-medium" htmlFor="job-answer">
              Your answer
            </label>
            <Input id="job-answer" aria-label="Your answer" value={answer} onChange={(e) => setAnswer(e.target.value)} />
            {answerError && (
              <div role="alert" className="callout callout-error">
                {answerError}
              </div>
            )}
            <DialogFooter>
              <Button variant="secondary" disabled={busy} onClick={() => setAnswerOpen(false)}>
                Close
              </Button>
              <Button disabled={busy || !answer.trim()} onClick={() => submitAnswer(pendingQuestion.question_id)}>
                Send answer
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}
