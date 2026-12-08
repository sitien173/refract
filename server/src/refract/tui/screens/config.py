"""Config tab: a tree of the config file, a form for the selected entry, and the save flow."""

from __future__ import annotations

import difflib
from collections.abc import Sequence
from pathlib import Path
from typing import Any, ClassVar

from rich.text import Text
from textual import work
from textual.app import ComposeResult
from textual.binding import Binding, BindingType
from textual.containers import Horizontal, Vertical, VerticalScroll
from textual.css.query import NoMatches
from textual.screen import ModalScreen
from textual.widgets import Input, Label, OptionList, Static, Tree
from textual.widgets.tree import TreeNode

from refract.config.edit import (
    SECTIONS,
    ConfigDocument,
    DocumentError,
    EditError,
    literal,
    parse_literal,
)
from refract.config.inspection import ConfigIssue, sha256_bytes
from refract.config.load import refract_home
from refract.config.models import CONFIG_FILE
from refract.config.write import (
    CommitError,
    commit_global,
    commit_project,
    project_config_path,
    validate_global,
    validate_project,
)
from refract.models import OrchestrationError
from refract.runner.projects import git_root
from refract.tui.screens import ConfirmScreen, DiffScreen, PromptScreen

STRING_KEYS = frozenset(
    {
        "id",
        "backend",
        "model",
        "backend_profile",
        "reasoning",
        "system_prompt",
        "host",
        "default_profile",
        "level",
        "extends",
    }
)
TARGET_KEYS = (
    "id",
    "backend",
    "model",
    "backend_profile",
    "reasoning",
    "system_prompt",
    "args",
    "max_concurrency",
    "retry",
    "env",
)
PROJECT_TARGET_KEYS = ("id", "env")
SECTION_KEYS = {
    "daemon": (
        "host",
        "port",
        "max_jobs",
        "default_profile",
        "breaker_failure_threshold",
        "breaker_base_cooldown_s",
        "breaker_max_cooldown_s",
        "ask_timeout_s",
        "mcp_auth",
    ),
    "logging": ("level", "file", "max_bytes", "backup_count"),
    "notifications": ("enabled",),
}
STARTER_AGENT_KEYS = ("worker-implement", "code-review", "adviser", "general")
RESTART_DAEMON_KEYS = ("host", "port", "max_jobs", "ask_timeout_s", "mcp_auth")
NEW_TARGET = {"backend": "claude", "model": "sonnet"}
MISSING_HINT = (
    "The global config file does not exist: {path}. Run /refract:setting-up-refract, or copy "
    "server/config.v4.toml to that path, then press r."
)

Entry = tuple[str, str]


def restart_required(before: bytes, after: bytes) -> bool:
    """True when the edit changes a key that the daemon reads only at start."""
    try:
        old, new = ConfigDocument.parse(before), ConfigDocument.parse(after)
    except DocumentError:
        return True
    old_daemon, new_daemon = old.get_section("daemon"), new.get_section("daemon")
    if any(old_daemon.get(key) != new_daemon.get(key) for key in RESTART_DAEMON_KEYS):
        return True
    return old.get_section("logging") != new.get_section("logging")


def describe_issues(issues: Sequence[ConfigIssue]) -> str:
    lines = []
    for issue in issues:
        where = ".".join(str(part) for part in issue.loc)
        lines.append(
            f"- {issue.msg}"
            + (f" [{where}]" if where else "")
            + (f" {issue.hint}" if issue.hint else "")
        )
    return "The config is not valid:\n" + "\n".join(lines)


def _convert(key: str, text: str) -> Any:
    if not text:
        return None
    if key in STRING_KEYS:
        return text
    if key == "file":
        return False if text == "false" else text
    return parse_literal(text)


def _display(key: str, value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, str) and (key in STRING_KEYS or key == "file"):
        return value
    return literal(value)


def _selection(text: str) -> tuple[list[str] | None, int | None, str | None]:
    """Read an agent field: a TOML string, list, or table, or bare comma-separated ids."""
    if not text:
        return None, None, None
    try:
        value = parse_literal(text)
    except EditError:
        value = [part.strip() for part in text.split(",") if part.strip()]
    if isinstance(value, str):
        return [value], None, None
    if isinstance(value, list):
        return [str(item) for item in value], None, None
    if isinstance(value, dict):
        raw_targets = value.get("targets")
        targets = (
            [raw_targets]
            if isinstance(raw_targets, str)
            else [str(item) for item in raw_targets]
            if isinstance(raw_targets, list)
            else []
        )
        timeout = value.get("timeout_s")
        reasoning = value.get("reasoning")
        return (
            targets,
            timeout if isinstance(timeout, int) and not isinstance(timeout, bool) else None,
            reasoning if isinstance(reasoning, str) and reasoning else None,
        )
    raise EditError(f"Not a target selection: {text}")


class ProjectScreen(ModalScreen[str | None]):
    """Pick a known project root or type a path inside a Git repository."""

    BINDINGS: ClassVar[list[BindingType]] = [Binding("escape", "cancel", "Cancel")]
    DEFAULT_CSS = (
        "ProjectScreen > Vertical { width: 90; height: auto; border: thick $accent; padding: 1; }"
    )

    def __init__(self, roots: list[Path] | None) -> None:
        super().__init__()
        self.roots = roots or []
        self.known = roots is not None

    def compose(self) -> ComposeResult:
        with Vertical():
            if self.known:
                yield Label("Known projects:")
            else:
                yield Label("The daemon is not running, so known projects are not available.")
            yield OptionList(*[root.as_posix() for root in self.roots], id="project-list")
            yield Label("Or type a path inside a Git repository:")
            yield Input(id="project-path")

    def on_option_list_option_selected(self, event: OptionList.OptionSelected) -> None:
        self.dismiss(self.roots[event.option_index].as_posix())

    def on_input_submitted(self, event: Input.Submitted) -> None:
        self.dismiss(event.value.strip() or None)

    def action_cancel(self) -> None:
        self.dismiss(None)


class ConfigPane(Vertical):
    """Edits the global config file or one project file. Only config/write.py writes files."""

    BINDINGS: ClassVar[list[BindingType]] = [
        Binding("n", "new", "New"),
        Binding("c", "clone", "Clone"),
        Binding("d", "delete", "Delete"),
        Binding("s", "save", "Save"),
        Binding("ctrl+s", "save", "Save", show=False),
        Binding("r", "reload", "Reload"),
        Binding("p", "project", "Project"),
        Binding("g", "global_config", "Global"),
    ]
    DEFAULT_CSS = """
    ConfigPane > Horizontal { height: 1fr; }
    #config-tree { width: 40; }
    #config-form { width: 1fr; padding: 0 1; }
    #config-message { height: auto; max-height: 12; }
    """

    def __init__(self, global_path: Path | None = None) -> None:
        super().__init__(id="config-pane")
        self.global_path = global_path or refract_home() / CONFIG_FILE
        self.root: Path | None = None
        self.document: ConfigDocument | None = None
        self.original = b""
        self.revision: str | None = None
        self.edits = 0
        self.selected: Entry | None = None
        self.read_only = True
        self.status = "not loaded"

    @property
    def path(self) -> Path:
        return self.global_path if self.root is None else project_config_path(self.root)

    @property
    def dirty(self) -> bool:
        return self.document is not None and self.document.dumps() != self.original

    def compose(self) -> ComposeResult:
        yield Static("", id="config-scope", markup=False)
        with Horizontal():
            yield Tree(Text("Config"), id="config-tree")
            yield VerticalScroll(id="config-form")
        yield Static("", id="config-message", markup=False)

    async def on_mount(self) -> None:
        await self.load()

    def message(self, text: str) -> None:
        self.query_one("#config-message", Static).update(text)

    def _changed(self) -> None:
        self.app.refresh_status()  # type: ignore[attr-defined]

    async def load(self) -> None:
        """Read the file from disk. A short local read, so it runs on the event loop."""
        self.edits = 0
        self.selected = None
        path = self.path
        scope = (
            "Global config" if self.root is None else f"Project config for {self.root.as_posix()}"
        )
        self.query_one("#config-scope", Static).update(f"{scope}: {path.as_posix()}")
        try:
            data = path.read_bytes()
            self.revision = sha256_bytes(data)
        except FileNotFoundError:
            data, self.revision = b"", None
            if self.root is None:
                self.document, self.read_only, self.status = None, True, "missing"
                await self._rebuild()
                self.message(MISSING_HINT.format(path=path.as_posix()))
                return
        try:
            self.document = ConfigDocument.parse(data)
        except DocumentError as exc:
            self.document, self.read_only, self.status = None, True, "syntax error"
            await self._rebuild()
            self.message(
                f"TOML error at line {exc.line}, column {exc.col}: {exc}\n"
                "The forms are read-only. Fix the file in an editor, then press r."
            )
            return
        self.original, self.read_only = data, False
        self.status = "loaded" if self.revision else "new file"
        await self._rebuild()
        self.message("" if self.revision else "The project file does not exist. Save creates it.")

    async def _rebuild(self) -> None:
        tree = self.query_one("#config-tree", Tree)
        tree.clear()
        tree.root.set_label(Text("Global config" if self.root is None else "Project config"))
        tree.root.expand()
        await self.query_one("#config-form", VerticalScroll).remove_children()
        self._changed()
        document = self.document
        if document is None:
            return
        if self.root is None:
            for name in SECTIONS:
                tree.root.add_leaf(Text(f"[{name}]"), data=("section", name))
        targets = tree.root.add(Text("targets"), data=("targets", ""), expand=True)
        for target_id in document.target_ids():
            targets.add_leaf(Text(target_id), data=("target", target_id))
        profiles = tree.root.add(Text("profiles"), data=("profiles", ""), expand=True)
        for profile_id in document.profile_ids():
            profiles.add_leaf(Text(profile_id), data=("profile", profile_id))

    def _node(self, entry: Entry) -> TreeNode[Entry] | None:
        tree: Tree[Entry] = self.query_one("#config-tree", Tree)
        stack = [tree.root]
        while stack:
            node = stack.pop()
            if node.data == entry:
                return node
            stack += list(node.children)
        return None

    async def select(self, entry: Entry) -> None:
        await self.show_form(entry)
        node = self._node(entry)
        if node is not None:
            self.query_one("#config-tree", Tree).move_cursor(node)

    async def on_tree_node_selected(self, event: Tree.NodeSelected[Entry]) -> None:
        entry = event.node.data
        if (
            entry is None
            or entry[0] not in ("section", "target", "profile")
            or entry == self.selected
        ):
            return
        if self.apply_form():
            await self.show_form(entry)

    def _fields(self, entry: Entry) -> tuple[tuple[str, ...], dict[str, Any]]:
        assert self.document is not None
        kind, ident = entry
        if kind == "section":
            return SECTION_KEYS[ident], self.document.get_section(ident)
        if kind == "target":
            keys = TARGET_KEYS if self.root is None else PROJECT_TARGET_KEYS
            return keys, self.document.get_target(ident)
        profile = self.document.get_profile(ident)
        extra = [key for key in profile if key != "extends" and key not in STARTER_AGENT_KEYS]
        return ("extends", *STARTER_AGENT_KEYS, *extra), profile

    async def show_form(self, entry: Entry) -> None:
        form = self.query_one("#config-form", VerticalScroll)
        await form.remove_children()
        self.selected = entry
        keys, values = self._fields(entry)
        widgets: list[Label | Input] = [Label(f"{entry[0]} {entry[1]}", markup=False)]
        for key in keys:
            widgets.append(Label(key, markup=False))
            field = Input(
                value=_display(key, values.get(key)), id=f"field-{key}", disabled=self.read_only
            )
            field.tooltip = 'Write lists and tables as TOML, such as ["a"] or { KEY = "v" }.'
            widgets.append(field)
        await form.mount_all(widgets)

    def on_input_submitted(self, event: Input.Submitted) -> None:
        if event.input.id and event.input.id.startswith("field-"):
            event.stop()
            self.apply_form()

    def apply_form(self) -> bool:
        """Copy the form values into the document. Returns False on a value that is not valid."""
        document, entry = self.document, self.selected
        if document is None or entry is None or self.read_only:
            return True
        before = document.dumps()
        fields = {
            field.id[6:]: field.value.strip()
            for field in self.query("#config-form Input").results(Input)
            if field.id
        }
        kind, ident = entry
        try:
            for key, text in sorted(fields.items(), key=lambda item: item[0] == "id"):
                if kind == "section":
                    document.set_section_value(ident, key, _convert(key, text))
                elif kind == "target":
                    if key == "id" and not text:
                        raise EditError("A target needs a non-empty id.")
                    document.set_target_value(ident, key, _convert(key, text))
                    if key == "id":
                        entry = ("target", text)
                elif key == "extends":
                    document.set_profile_extends(ident, text or None)
                else:
                    targets, timeout, reasoning = _selection(text)
                    current = document.get_profile(ident).get(key)
                    if _selection(_display(key, current)) != (targets, timeout, reasoning):
                        document.set_profile_agent(ident, key, targets, timeout, reasoning)
        except EditError as exc:
            self.message(str(exc))
            return False
        if document.dumps() != before:
            self.edits += 1
            if entry != self.selected:
                self.selected = entry
                self.run_worker(self._rebuild_and_select(entry))
            self._changed()
        return True

    async def _rebuild_and_select(self, entry: Entry) -> None:
        await self._rebuild()
        await self.select(entry)

    def _cursor_kind(self) -> str | None:
        node = self.query_one("#config-tree", Tree).cursor_node
        data = node.data if node is not None else None
        if data is None:
            return self.selected[0] if self.selected else None
        return {"targets": "target", "profiles": "profile"}.get(data[0], data[0])

    def _editable(self) -> bool:
        if self.document is None or self.read_only:
            self.message("The config is not loaded. Fix the file, then press r.")
            return False
        return self.apply_form()

    def action_new(self) -> None:
        if not self._editable():
            return
        kind = self._cursor_kind()
        if kind not in ("target", "profile"):
            self.message("Move the cursor to targets or profiles, then press n.")
            return
        self.app.push_screen(
            PromptScreen(f"New {kind} id:"), lambda ident: self._create(kind, ident)
        )

    async def _create(self, kind: str, ident: str | None) -> None:
        if not ident or self.document is None:
            return
        try:
            if kind == "target":
                values = {"id": ident} if self.root is not None else {"id": ident, **NEW_TARGET}
                self.document.add_target(values)
            else:
                self.document.add_profile(ident)
                default = self.document.get_section("daemon").get("default_profile")
                if self.root is None and isinstance(default, str) and default != ident:
                    self.document.set_profile_extends(ident, default)
        except EditError as exc:
            self.message(str(exc))
            return
        await self._after_change((kind, ident), f"Created {kind} {ident}.")

    async def _after_change(self, entry: Entry | None, text: str) -> None:
        self.edits += 1
        await self._rebuild()
        if entry is not None:
            await self.select(entry)
        self.message(text)

    def action_clone(self) -> None:
        if not self._editable():
            return
        if self.selected is None or self.selected[0] not in ("target", "profile"):
            self.message("Select a target or a profile to clone.")
            return
        kind, ident = self.selected
        self.app.push_screen(
            PromptScreen(f"Id for the copy of {kind} {ident}:", f"{ident}-copy"),
            lambda new_id: self._clone(kind, ident, new_id),
        )

    async def _clone(self, kind: str, ident: str, new_id: str | None) -> None:
        if not new_id or self.document is None:
            return
        try:
            if kind == "target":
                self.document.clone_target(ident, new_id)
            else:
                self.document.clone_profile(ident, new_id)
        except EditError as exc:
            self.message(str(exc))
            return
        await self._after_change((kind, new_id), f"Cloned {kind} {ident} to {new_id}.")

    def action_delete(self) -> None:
        if not self._editable():
            return
        if self.selected is None or self.selected[0] not in ("target", "profile"):
            self.message("Select a target or a profile to delete.")
            return
        assert self.document is not None
        kind, ident = self.selected
        refs = (
            self.document.target_references(ident)
            if kind == "target"
            else self.document.profile_references(ident)
        )
        question = f"Delete {kind} {ident}?"
        if refs:
            question += (
                "\nThese entries still name it, and save is blocked until you fix them:\n"
                + "\n".join(refs)
            )
        self.app.push_screen(
            ConfirmScreen(question), lambda yes: self._delete(kind, ident, bool(yes))
        )

    async def _delete(self, kind: str, ident: str, confirmed: bool) -> None:
        if not confirmed or self.document is None:
            return
        if kind == "target":
            self.document.delete_target(ident)
        else:
            self.document.delete_profile(ident)
        self.selected = None
        await self._after_change(None, f"Deleted {kind} {ident}.")

    def action_save(self) -> None:
        if not self._editable():
            return
        assert self.document is not None
        data = self.document.dumps()
        if data == self.original and self.revision is not None:
            self.message("There are no changes to save.")
            return
        self.message("Checking the config...")
        self._validate(data)

    @work(thread=True, exclusive=True, group="config-save")
    def _validate(self, data: bytes) -> None:
        roots: list[Path] | None = None
        if self.root is None:
            roots = self.app.client.project_roots()  # type: ignore[attr-defined]
            issues = validate_global(data, self.path, roots or [])
        else:
            issues = validate_project(self.root, data)
        self.app.call_from_thread(self._validated, data, issues, roots)

    def _validated(self, data: bytes, issues: list[ConfigIssue], roots: list[Path] | None) -> None:
        if issues:
            self.show_issues(issues)
            return
        notes = []
        restart = self.root is None and restart_required(self.original, data)
        notes.append(
            "Restart required: the daemon reads these keys only at start."
            if restart
            else "The change applies at the next tool call."
        )
        unchecked = self.root is None and roots is None
        if unchecked:
            notes.append("Warning: the daemon is not running, so project files were not checked.")
        diff = "".join(
            difflib.unified_diff(
                self.original.decode("utf-8", errors="replace").splitlines(keepends=True),
                data.decode("utf-8", errors="replace").splitlines(keepends=True),
                fromfile=self.path.as_posix(),
                tofile=self.path.as_posix() + " (new)",
            )
        )

        def confirm_unchecked(again: bool | None) -> None:
            if again:
                self._commit(data, roots, restart)
            else:
                self.message("Save cancelled.")

        def confirmed(save: bool | None) -> None:
            if not save:
                self.message("Save cancelled.")
            elif unchecked:
                self.app.push_screen(
                    ConfirmScreen("Project files were not checked. Save anyway?"),
                    confirm_unchecked,
                )
            else:
                self._commit(data, roots, restart)

        self.app.push_screen(DiffScreen(diff, notes), confirmed)

    def show_issues(self, issues: Sequence[ConfigIssue]) -> None:
        self.message(describe_issues(issues))
        self.run_worker(self.focus_loc(issues[0].loc))

    async def focus_loc(self, loc: Sequence[object]) -> None:
        """Select the entry at an issue loc and focus its field."""
        document = self.document
        if document is None or not loc or loc[0] == "project":
            return
        head, rest = loc[0], list(loc[1:])
        entry: Entry | None = None
        key = None
        if head in SECTIONS and self.root is None:
            entry, key = ("section", str(head)), rest[0] if rest else None
        elif head == "targets" and rest:
            ident = rest[0]
            ids = document.target_ids()
            if isinstance(ident, int) and 0 <= ident < len(ids):
                ident = ids[ident]
            entry, key = ("target", str(ident)), rest[1] if len(rest) > 1 else "id"
        elif head == "profiles" and rest:
            entry, key = ("profile", str(rest[0])), rest[1] if len(rest) > 1 else "extends"
        if entry is None or self._node(entry) is None:
            return
        await self.select(entry)
        try:
            self.query_one(f"#field-{key}", Input).focus()
        except NoMatches:
            pass

    @work(thread=True, exclusive=True, group="config-save")
    def _commit(self, data: bytes, roots: list[Path] | None, restart: bool) -> None:
        try:
            if self.root is None:
                commit_global(self.path, data, self.revision or "", roots or [])
            else:
                commit_project(self.root, data, self.revision)
        except CommitError as exc:
            self.app.call_from_thread(self._commit_failed, exc)
        else:
            self.app.call_from_thread(self._committed, restart)

    async def _committed(self, restart: bool) -> None:
        await self.load()
        if restart:
            self.app.restart_required = True  # type: ignore[attr-defined]
            self.message("Saved. Restart required: restart the daemon on the Daemon tab.")
        else:
            self.message("Saved. The change applies at the next tool call.")
        self._changed()

    def _commit_failed(self, exc: CommitError) -> None:
        if exc.code == "revision_conflict":
            self.message(
                "The file changed on disk since it was loaded. "
                "Press r to reload and discard your edits."
            )
        elif exc.issues:
            self.show_issues(exc.issues)
        else:
            self.message(f"{exc.code}: {exc}")

    def _confirm_discard(self, then: Any) -> None:
        if self.dirty:
            self.app.push_screen(
                ConfirmScreen("Discard the unsaved edits?"), lambda yes: then() if yes else None
            )
        else:
            then()

    def action_reload(self) -> None:
        self._confirm_discard(lambda: self.run_worker(self.load()))

    def action_global_config(self) -> None:
        def switch() -> None:
            self.root = None
            self.run_worker(self.load())

        self._confirm_discard(switch)

    def action_project(self) -> None:
        self._confirm_discard(self._pick_project)

    @work(thread=True, exclusive=True, group="config-project")
    def _pick_project(self) -> None:
        roots = self.app.client.project_roots()  # type: ignore[attr-defined]

        def resolve(path: str | None) -> None:
            self._resolve_project(path)

        self.app.call_from_thread(lambda: self.app.push_screen(ProjectScreen(roots), resolve))

    @work(thread=True, exclusive=True, group="config-project")
    def _resolve_project(self, path: str | None) -> None:
        if not path:
            return
        try:
            root = git_root(path)
        except OrchestrationError as exc:
            self.app.call_from_thread(self.message, f"{exc} {exc.next_action or ''}".strip())
            return
        self.app.call_from_thread(self._open_project, root)

    async def _open_project(self, root: Path) -> None:
        self.root = root
        await self.load()


__all__ = ["ConfigPane", "ProjectScreen", "describe_issues", "restart_required"]
