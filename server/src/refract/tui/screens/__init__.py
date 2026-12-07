"""Screens and panes of the Refract TUI, and the shared modal dialogs."""

from __future__ import annotations

from typing import ClassVar

from textual.app import ComposeResult
from textual.binding import Binding, BindingType
from textual.containers import Horizontal, Vertical, VerticalScroll
from textual.screen import ModalScreen
from textual.widgets import Button, Input, Label, Static


class ConfirmScreen(ModalScreen[bool]):
    """Ask a yes or no question."""

    BINDINGS: ClassVar[list[BindingType]] = [Binding("y", "answer(True)", "Yes"), Binding("n,escape", "answer(False)", "No")]
    DEFAULT_CSS = (
        "ConfirmScreen > Vertical { width: 70; height: auto; border: thick $accent; padding: 1; }"
    )

    def __init__(self, question: str) -> None:
        super().__init__()
        self.question = question

    def compose(self) -> ComposeResult:
        with Vertical():
            yield Static(self.question, markup=False)
            with Horizontal():
                yield Button("Yes", id="yes", variant="primary")
                yield Button("No", id="no")

    def on_button_pressed(self, event: Button.Pressed) -> None:
        self.dismiss(event.button.id == "yes")

    def action_answer(self, value: bool) -> None:
        self.dismiss(value)


class PromptScreen(ModalScreen[str | None]):
    """Ask for one line of text. Escape cancels."""

    BINDINGS: ClassVar[list[BindingType]] = [Binding("escape", "cancel", "Cancel")]
    DEFAULT_CSS = (
        "PromptScreen > Vertical { width: 80; height: auto; border: thick $accent; padding: 1; }"
    )

    def __init__(self, label: str, value: str = "") -> None:
        super().__init__()
        self.label = label
        self.value = value

    def compose(self) -> ComposeResult:
        with Vertical():
            yield Label(self.label, markup=False)
            yield Input(value=self.value, id="prompt-input")

    def on_input_submitted(self, event: Input.Submitted) -> None:
        self.dismiss(event.value.strip() or None)

    def action_cancel(self) -> None:
        self.dismiss(None)


class DiffScreen(ModalScreen[bool]):
    """Show the full byte diff and notes before a save."""

    BINDINGS: ClassVar[list[BindingType]] = [
        Binding("y", "answer(True)", "Save"),
        Binding("n,escape", "answer(False)", "Cancel"),
    ]
    DEFAULT_CSS = """
    DiffScreen > Vertical { width: 95%; height: 90%; border: thick $accent; padding: 1; }
    DiffScreen VerticalScroll { height: 1fr; }
    DiffScreen Horizontal { height: auto; }
    """

    def __init__(self, diff: str, notes: list[str]) -> None:
        super().__init__()
        self.diff = diff
        self.notes = notes

    def compose(self) -> ComposeResult:
        with Vertical():
            with VerticalScroll():
                yield Static(self.diff, id="diff-text", markup=False)
            yield Static("\n".join(self.notes), id="diff-notes", markup=False)
            with Horizontal():
                yield Button("Save", id="save", variant="primary")
                yield Button("Cancel", id="cancel")

    def on_button_pressed(self, event: Button.Pressed) -> None:
        self.dismiss(event.button.id == "save")

    def action_answer(self, value: bool) -> None:
        self.dismiss(value)


__all__ = ["ConfirmScreen", "DiffScreen", "PromptScreen"]
