import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { DashboardApiError, type SessionAsk } from "../api";
import { SessionAskCard } from "./SessionAskCard";

function makeAsk(overrides: Partial<SessionAsk> = {}): SessionAsk {
  return {
    id: "ask-1",
    kind: "question",
    session_id: "sess-1",
    cwd: "/repo/app",
    questions: [
      {
        question: "Which environment?",
        header: "Env",
        options: [
          { label: "staging", description: "Safe to test" },
          { label: "prod", description: "Live users" },
        ],
        multiSelect: false,
      },
    ],
    message: "",
    created_at: "2026-12-17T10:00:00Z",
    deadline_at: "2026-12-17T10:10:00Z",
    ...overrides,
  };
}

const multiQuestion = {
  question: "Which checks?",
  header: "Checks",
  options: [
    { label: "lint", description: "Style" },
    { label: "unit", description: "Fast" },
    { label: "e2e", description: "Slow" },
  ],
  multiSelect: true,
};

describe("SessionAskCard", () => {
  it("shows a single-choice question as radio inputs and submits the chosen label", () => {
    const onSubmit = vi.fn().mockResolvedValue({ state: "answered" });
    render(<SessionAskCard ask={makeAsk()} onSubmit={onSubmit} />);

    const group = screen.getByRole("group", { name: /Which environment\?/ });
    const radios = within(group).getAllByRole("radio");
    expect(radios.map((r) => (r as HTMLInputElement).labels?.[0]?.textContent)).toEqual([expect.stringContaining("staging"), expect.stringContaining("prod")]);
    expect(screen.getByRole("button", { name: "Submit" })).toBeDisabled();

    fireEvent.click(screen.getByRole("radio", { name: /staging/ }));
    fireEvent.click(screen.getByRole("radio", { name: /prod/ }));
    expect(screen.getByRole("radio", { name: /staging/ })).not.toBeChecked();
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));

    expect(onSubmit).toHaveBeenCalledWith({ answers: { "Which environment?": { labels: ["prod"], other: "" } } });
  });

  it("submits a question named constructor", () => {
    const onSubmit = vi.fn().mockResolvedValue({ state: "answered" });
    const question = { ...makeAsk().questions[0], question: "constructor" };
    render(<SessionAskCard ask={makeAsk({ questions: [question] })} onSubmit={onSubmit} />);

    fireEvent.click(screen.getByRole("radio", { name: /staging/ }));
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));
    expect(onSubmit).toHaveBeenCalledWith({ answers: { constructor: { labels: ["staging"], other: "" } } });
  });

  it("uses native controls in one form, so the keyboard moves between radios and Enter submits", () => {
    const onSubmit = vi.fn().mockResolvedValue({ state: "answered" });
    const { container } = render(<SessionAskCard ask={makeAsk()} onSubmit={onSubmit} />);

    const radios = screen.getAllByRole("radio") as HTMLInputElement[];
    expect(new Set(radios.map((r) => r.name)).size).toBe(1);
    expect(radios.every((r) => r.tabIndex !== -1)).toBe(true);
    const form = container.querySelector("form");
    expect(form).not.toBeNull();
    expect(screen.getByRole("button", { name: "Submit" })).toHaveAttribute("type", "submit");

    fireEvent.click(radios[0]);
    fireEvent.submit(form as HTMLFormElement);
    expect(onSubmit).toHaveBeenCalledWith({ answers: { "Which environment?": { labels: ["staging"], other: "" } } });
  });

  it("shows a multi-choice question as checkboxes and submits every checked label", () => {
    const onSubmit = vi.fn().mockResolvedValue({ state: "answered" });
    render(<SessionAskCard ask={makeAsk({ questions: [multiQuestion] })} onSubmit={onSubmit} />);

    expect(screen.getAllByRole("checkbox")).toHaveLength(3);
    expect(screen.queryByRole("radio")).toBeNull();
    fireEvent.click(screen.getByRole("checkbox", { name: /lint/ }));
    fireEvent.click(screen.getByRole("checkbox", { name: /e2e/ }));
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));

    expect(onSubmit).toHaveBeenCalledWith({ answers: { "Which checks?": { labels: ["lint", "e2e"], other: "" } } });
  });

  it("submits Other text, and typing Other clears the chosen radio", () => {
    const onSubmit = vi.fn().mockResolvedValue({ state: "answered" });
    render(<SessionAskCard ask={makeAsk()} onSubmit={onSubmit} />);

    fireEvent.click(screen.getByRole("radio", { name: /staging/ }));
    fireEvent.change(screen.getByRole("textbox", { name: /Other answer for Which environment\?/ }), { target: { value: "canary" } });
    expect(screen.getByRole("radio", { name: /staging/ })).not.toBeChecked();
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));

    expect(onSubmit).toHaveBeenCalledWith({ answers: { "Which environment?": { labels: [], other: "canary" } } });
  });

  it("keeps Submit disabled until every question has an answer", () => {
    const ask = makeAsk({ questions: [makeAsk().questions[0], multiQuestion] });
    render(<SessionAskCard ask={ask} onSubmit={vi.fn().mockResolvedValue({ state: "answered" })} />);

    fireEvent.click(screen.getByRole("radio", { name: /staging/ }));
    expect(screen.getByRole("button", { name: "Submit" })).toBeDisabled();
    fireEvent.change(screen.getByRole("textbox", { name: /Other answer for Which checks\?/ }), { target: { value: "none" } });
    expect(screen.getByRole("button", { name: "Submit" })).toBeEnabled();
  });

  it("shows a reply request as plain text with a labelled text area and sends the reply", () => {
    const onSubmit = vi.fn().mockResolvedValue({ state: "answered" });
    const ask = makeAsk({ kind: "reply", questions: [], message: "Which file should I edit?" });
    render(<SessionAskCard ask={ask} onSubmit={onSubmit} />);

    expect(screen.getByText("Which file should I edit?")).toBeInTheDocument();
    expect(screen.queryByRole("radio")).toBeNull();
    const reply = screen.getByRole("textbox", { name: "Reply" });
    expect(reply.tagName).toBe("TEXTAREA");
    expect(screen.getByRole("button", { name: "Submit" })).toBeDisabled();
    fireEvent.change(reply, { target: { value: "main.py" } });
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));

    expect(onSubmit).toHaveBeenCalledWith({ reply: "main.py" });
  });

  it.each(["allow", "deny"] as const)("renders permission details as text and sends %s", async (verdict) => {
    const onSubmit = vi.fn().mockResolvedValue({ state: "answered" });
    const preview = '<img src=x onerror="alert(1)">';
    const ask = { ...makeAsk(), kind: "permission" as const, request_id: "req-1", tool_name: "Bash", description: "Run command", input_preview: preview };
    const { container } = render(<SessionAskCard ask={ask} onSubmit={onSubmit} />);

    expect(screen.getByText("Bash")).toBeInTheDocument();
    expect(screen.getByText("Run command")).toBeInTheDocument();
    expect(screen.getByText(preview)).toBeInTheDocument();
    expect(container.querySelector("img")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: verdict === "allow" ? "Allow" : "Deny" }));
    expect(onSubmit).toHaveBeenCalledWith({ verdict });
  });

  it("shows Answered elsewhere and disables the form when the server answers 409", async () => {
    const onSubmit = vi.fn().mockRejectedValue(new DashboardApiError("Session ask is closed", 409, "ask_closed"));
    render(<SessionAskCard ask={makeAsk()} onSubmit={onSubmit} />);

    fireEvent.click(screen.getByRole("radio", { name: /staging/ }));
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));

    expect(await screen.findByText("Answered elsewhere")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Submit" })).toBeDisabled();
  });

  it("shows another server error as an alert and keeps the form usable", async () => {
    const onSubmit = vi.fn().mockRejectedValue(new DashboardApiError("Unknown label", 400, "invalid_request"));
    render(<SessionAskCard ask={makeAsk()} onSubmit={onSubmit} />);

    fireEvent.click(screen.getByRole("radio", { name: /staging/ }));
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));

    expect(await screen.findByRole("alert")).toHaveTextContent("Unknown label");
    expect(screen.queryByText("Answered elsewhere")).toBeNull();
    await waitFor(() => expect(screen.getByRole("button", { name: "Submit" })).toBeEnabled());
  });

  it("renders question, option, and message text as plain text, not HTML or Markdown", () => {
    const html = '<img src=x onerror="alert(1)"> **bold**';
    const ask = makeAsk({
      questions: [{ question: html, header: "<b>H</b>", options: [{ label: "<i>one</i>", description: "[link](http://x)" }], multiSelect: false }],
    });
    const { container } = render(<SessionAskCard ask={ask} onSubmit={vi.fn()} />);

    expect(container.querySelector("img, b, i, a, strong")).toBeNull();
    expect(screen.getByText(html)).toBeInTheDocument();
    expect(screen.getByText("[link](http://x)")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("radio", { name: /<i>one<\/i>/ }));
  });

  it("is at most 720 px wide and titles itself one level below the section heading", () => {
    render(<SessionAskCard ask={makeAsk()} onSubmit={vi.fn()} />);
    expect(screen.getByRole("article")).toHaveClass("max-w-[720px]");
    expect(screen.getByRole("heading", { level: 3, name: "Session question" })).toBeInTheDocument();
  });
});
