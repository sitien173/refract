import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { settle } from "../test/async";
import { JobActions } from "./JobActions";
import { JobDetailContext } from "./job/JobDetailContext";

type Props = React.ComponentProps<typeof JobActions>;
const question = { question_id: "q1", text: "Proceed?" };
const props = (overrides: Partial<Props> = {}): Props => ({
  jobId: "j1",
  state: "running",
  dismissed: false,
  busy: false,
  pendingQuestion: null,
  onCancel: vi.fn(),
  onRetry: vi.fn(),
  onAnswer: vi.fn(),
  onDismiss: vi.fn(),
  ...overrides,
});
const typeAnswer = (value: string) => {
  fireEvent.click(screen.getByRole("button", { name: "Answer question" }));
  fireEvent.change(screen.getByLabelText("Your answer"), { target: { value } });
};

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

it("confirms cancellation before calling onCancel", async () => {
  const onCancel = vi.fn();
  render(<JobActions {...props({ onCancel })} />);
  fireEvent.click(screen.getByRole("button", { name: "Cancel job" }));
  await settle();
  expect(screen.getByRole("alertdialog")).toBeInTheDocument();
  expect(onCancel).not.toHaveBeenCalled();
  fireEvent.click(screen.getByRole("button", { name: "Confirm cancellation" }));
  await settle();
  expect(onCancel).toHaveBeenCalledTimes(1);
});

it("sends question_id with the answer and closes the dialog", async () => {
  const onAnswer = vi.fn().mockResolvedValue(undefined);
  render(<JobActions {...props({ pendingQuestion: question, onAnswer })} />);
  typeAnswer("Yes");
  fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
  await settle();
  expect(onAnswer).toHaveBeenCalledWith("q1", "Yes");
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
});

it("keeps a failed answer and draft in the dialog with an inline error", async () => {
  const onAnswer = vi.fn().mockRejectedValue(Error("question expired"));
  render(<JobActions {...props({ pendingQuestion: question, onAnswer })} />);
  typeAnswer("Keep this");
  fireEvent.click(screen.getByRole("button", { name: "Send answer" }));
  await settle();
  expect(screen.getByRole("alert")).toHaveTextContent("question expired");
  expect(screen.getByLabelText("Your answer")).toHaveValue("Keep this");
  expect(screen.getByRole("dialog")).toBeInTheDocument();
});

it("clears the answer draft when switching jobs", () => {
  const { rerender } = render(<JobActions {...props({ jobId: "one", pendingQuestion: { question_id: "q1", text: "Question one" } })} />);
  typeAnswer("old draft");
  rerender(<JobActions {...props({ jobId: "two", pendingQuestion: { question_id: "q2", text: "Question two" } })} />);
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  fireEvent.click(screen.getByRole("button", { name: "Answer question" }));
  expect(screen.getByLabelText("Your answer")).toHaveValue("");
});

it("shows Cancel only for queued or running jobs and Retry only for terminal jobs", () => {
  const { rerender } = render(<JobActions {...props({ state: "queued" })} />);
  expect(screen.getByRole("button", { name: "Cancel job" })).toBeEnabled();
  expect(screen.queryByRole("button", { name: /^(Retry|Run again)$/ })).not.toBeInTheDocument();
  rerender(<JobActions {...props({ state: "running" })} />);
  expect(screen.getByRole("button", { name: "Cancel job" })).toBeEnabled();
  expect(screen.queryByRole("button", { name: /^(Retry|Run again)$/ })).not.toBeInTheDocument();
  rerender(<JobActions {...props({ state: "succeeded" })} />);
  expect(screen.queryByRole("button", { name: "Cancel job" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Run again" })).toBeEnabled();
  for (const state of ["failed", "cancelled", "interrupted"]) {
    rerender(<JobActions {...props({ state })} />);
    expect(screen.queryByRole("button", { name: "Cancel job" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Retry" })).toBeEnabled();
  }
  rerender(<JobActions {...props({ state: null })} />);
  expect(screen.queryByRole("button")).not.toBeInTheDocument();
});

it("calls onRetry from Run again and Retry", () => {
  const onRetry = vi.fn();
  const { rerender } = render(<JobActions {...props({ state: "succeeded", onRetry })} />);
  fireEvent.click(screen.getByRole("button", { name: "Run again" }));
  rerender(<JobActions {...props({ state: "failed", onRetry })} />);
  fireEvent.click(screen.getByRole("button", { name: "Retry" }));
  expect(onRetry).toHaveBeenCalledTimes(2);
});

it("explains a queued cancellation differently from a running one", async () => {
  const { unmount } = render(<JobActions {...props({ state: "queued" })} />);
  fireEvent.click(screen.getByRole("button", { name: "Cancel job" }));
  await settle();
  expect(screen.getByRole("alertdialog")).toHaveTextContent("The queued job will not start.");
  unmount();
  render(<JobActions {...props({ state: "running" })} />);
  fireEvent.click(screen.getByRole("button", { name: "Cancel job" }));
  await settle();
  expect(screen.getByRole("alertdialog")).toHaveTextContent("A running job may take time to stop.");
});

it("cancels a running host job after it says that the agent keeps running, and keeps Answer", async () => {
  const onCancel = vi.fn();
  render(<JobActions {...props({ state: "running", host: true, pendingQuestion: question, onCancel })} />);
  expect(screen.getByText(/Cancel closes the job record\. It does not stop the agent/)).toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Answer question" })).toBeEnabled();
  fireEvent.click(screen.getByRole("button", { name: "Cancel job" }));
  await settle();
  expect(screen.getByRole("alertdialog")).toHaveTextContent("Stop the agent in the host session.");
  fireEvent.click(screen.getByRole("button", { name: "Confirm cancellation" }));
  await settle();
  expect(onCancel).toHaveBeenCalledOnce();
});

it("shows no Retry for a finished host job, while keeping Dismiss", () => {
  render(<JobActions {...props({ state: "failed", host: true })} />);
  expect(screen.queryByRole("button", { name: "Retry" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Cancel job" })).not.toBeInTheDocument();
  expect(screen.getByRole("button", { name: "Dismiss" })).toBeEnabled();
});

it("reads the host flag from the enclosing job detail when no prop is given", () => {
  render(
    <JobDetailContext.Provider value={{ host: true }}>
      <JobActions {...props({ state: "succeeded" })} />
    </JobDetailContext.Provider>,
  );
  expect(screen.queryByRole("button", { name: "Run again" })).not.toBeInTheDocument();
  expect(screen.getByText(/it cannot be retried here/)).toBeInTheDocument();
});

it("disables every action while a request is active", () => {
  const { rerender } = render(<JobActions {...props({ state: "failed", busy: true, pendingQuestion: question })} />);
  expect(screen.getByRole("button", { name: "Retry" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Answer question" })).toBeDisabled();
  expect(screen.getByRole("button", { name: "Dismiss" })).toBeDisabled();
  rerender(<JobActions {...props({ state: "running", busy: true })} />);
  expect(screen.getByRole("button", { name: "Cancel job" })).toBeDisabled();
});

it("shows Dismiss without confirmation only for failed, cancelled, and interrupted jobs, and Undismiss when dismissed", async () => {
  for (const hiddenState of ["queued", "running", "succeeded"]) {
    const { unmount } = render(<JobActions {...props({ state: hiddenState })} />);
    expect(screen.queryByRole("button", { name: "Dismiss" })).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: "Undismiss" })).not.toBeInTheDocument();
    unmount();
  }

  for (const dismissibleState of ["failed", "cancelled", "interrupted"]) {
    const onDismiss = vi.fn();
    const { rerender, unmount } = render(<JobActions {...props({ state: dismissibleState, dismissed: false, onDismiss })} />);
    fireEvent.click(screen.getByRole("button", { name: "Dismiss" }));
    await settle();
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    expect(onDismiss).toHaveBeenCalledWith(true);

    rerender(<JobActions {...props({ state: dismissibleState, dismissed: true, onDismiss })} />);
    fireEvent.click(screen.getByRole("button", { name: "Undismiss" }));
    await settle();
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
    expect(onDismiss).toHaveBeenCalledWith(false);
    unmount();
  }
});
