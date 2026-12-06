import type * as React from "react";
import { useEffect, useImperativeHandle, useState } from "react";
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

export type JobActionsHandle = {
  openCancel: () => void;
  openAnswer: () => void;
};

type JobActionsProps = {
  jobId?: string;
  pendingQuestion: { question_id: string; text: string } | null;
  busy: boolean;
  state?: string | null;
  onCancel: () => void | Promise<void>;
  onRetry: () => void | Promise<void>;
  onAnswer: (questionId: string, answer: string) => void | Promise<void>;
  actionsRef?: React.Ref<JobActionsHandle>;
};

export function JobActions({ jobId, pendingQuestion, busy, state, onCancel, onRetry, onAnswer, actionsRef }: JobActionsProps) {
  const [cancelOpen, setCancelOpen] = useState(false);
  const [answerOpen, setAnswerOpen] = useState(false);
  const [answer, setAnswer] = useState("");
  const [answerError, setAnswerError] = useState("");

  // Drafts belong to one job; switching jobs starts clean.
  // biome-ignore lint/correctness/useExhaustiveDependencies: jobId is the reset trigger; the effect body deliberately does not read it.
  useEffect(() => {
    setCancelOpen(false);
    setAnswer("");
    setAnswerError("");
    setAnswerOpen(false);
  }, [jobId]);

  const canCancel = state === "queued" || state === "running";
  const canRetry = isTerminalJobState(state);

  useImperativeHandle(
    actionsRef,
    () => ({
      openCancel: () => {
        if (!busy && canCancel) setCancelOpen(true);
      },
      openAnswer: () => {
        if (!busy && pendingQuestion) {
          setAnswerError("");
          setAnswerOpen(true);
        }
      },
    }),
    [busy, canCancel, pendingQuestion],
  );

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
    <div className="flex flex-wrap gap-2">
      <AlertDialog open={cancelOpen} onOpenChange={setCancelOpen}>
        <AlertDialogTrigger render={<Button variant="destructive" disabled={busy || !canCancel} />}>Cancel job</AlertDialogTrigger>
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>Cancel this job?</AlertDialogTitle>
            <AlertDialogDescription>A running job may take time to stop.</AlertDialogDescription>
          </AlertDialogHeader>
          <AlertDialogFooter>
            <AlertDialogCancel render={<Button variant="secondary" disabled={busy} />}>Keep job</AlertDialogCancel>
            <AlertDialogAction render={<Button disabled={busy} onClick={onCancel} />}>Confirm cancellation</AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>

      <Button variant="secondary" disabled={busy || !canRetry} onClick={onRetry}>
        Retry job
      </Button>

      {pendingQuestion && (
        <Dialog open={answerOpen} onOpenChange={changeAnswerOpen}>
          <DialogTrigger render={<Button disabled={busy} />}>Answer question</DialogTrigger>
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Answer question</DialogTitle>
            </DialogHeader>
            <form
              className="flex flex-col gap-4"
              onSubmit={(event) => {
                event.preventDefault();
                if (!busy && answer.trim()) void submitAnswer(pendingQuestion.question_id);
              }}
            >
              <p className="text-sm">{pendingQuestion.text}</p>
              <label className="text-[0.8125rem] font-medium text-muted-foreground" htmlFor="job-answer">
                Your answer
              </label>
              <Input id="job-answer" aria-label="Your answer" value={answer} onChange={(e) => setAnswer(e.target.value)} />
              {answerError && (
                <div role="alert" className="callout callout-error">
                  {answerError}
                </div>
              )}
              <DialogFooter>
                <Button type="button" variant="secondary" disabled={busy} onClick={() => setAnswerOpen(false)}>
                  Close
                </Button>
                <Button type="submit" disabled={busy || !answer.trim()}>
                  Send answer
                </Button>
              </DialogFooter>
            </form>
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}
