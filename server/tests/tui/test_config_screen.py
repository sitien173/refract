"""Pilot tests for the Config tab."""

from __future__ import annotations

from pathlib import Path

import pytest

pytest.importorskip("textual")

from textual.widgets import Input, Tree

from refract.config.load import load_config, load_project_config
from refract.tui.app import RefractApp
from refract.tui.screens import ConfirmScreen, DiffScreen
from refract.tui.screens.config import ConfigPane, ProjectScreen
from tests.orchestration_helpers import repository
from tests.tui.support import GLOBAL, FakeClient, FakeOps, settle, text

SIZE = (140, 45)


@pytest.fixture
def global_path(tmp_path: Path, monkeypatch: pytest.MonkeyPatch) -> Path:
    home = tmp_path / "home"
    home.mkdir()
    monkeypatch.setenv("REFRACT_HOME", str(home))
    path = home / "config.toml"
    path.write_text(GLOBAL, encoding="utf-8")
    return path


def make_app(client: FakeClient | None = None) -> RefractApp:
    return RefractApp(client=client or FakeClient(), ops=FakeOps())


async def open_entry(pilot, entry: tuple[str, str]) -> ConfigPane:
    pane = pilot.app.query_one(ConfigPane)
    await pane.select(entry)
    pilot.app.query_one("#config-tree", Tree).focus()
    await pilot.pause()
    return pane


async def set_field(pilot, key: str, value: str) -> None:
    field = pilot.app.query_one(f"#field-{key}", Input)
    field.value = value
    field.focus()
    await pilot.press("enter")
    pilot.app.query_one("#config-tree", Tree).focus()
    await pilot.pause()


@pytest.mark.asyncio
async def test_new_target_saves_a_file_that_load_config_accepts(global_path: Path) -> None:
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = await open_entry(pilot, ("target", "a"))
        pane.query_one("#config-tree", Tree).move_cursor(pane._node(("targets", "")))
        await pilot.press("n")
        await pilot.press(*"c1", "enter")
        await settle(pilot)
        assert pane.selected == ("target", "c1")
        assert pane.dirty
        await pilot.press("s")
        await settle(pilot)
        assert isinstance(app.screen, DiffScreen)
        assert '+id = "c1"' in app.screen.diff
        await pilot.press("y")
        await settle(pilot)
        assert "Saved." in text(pilot, "#config-message")
        assert not pane.dirty
    assert "c1" in [target.id for target in load_config(global_path).targets]
    assert global_path.read_text(encoding="utf-8").startswith("# Global config\n")


@pytest.mark.asyncio
async def test_schema_issue_blocks_save_and_focuses_the_field(global_path: Path) -> None:
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        await open_entry(pilot, ("target", "b"))
        await set_field(pilot, "max_concurrency", '"many"')
        await pilot.press("s")
        await settle(pilot)
        assert not isinstance(app.screen, DiffScreen)
        assert "max_concurrency" in text(pilot, "#config-message")
        assert app.focused is not None and app.focused.id == "field-max_concurrency"
    assert global_path.read_text(encoding="utf-8") == GLOBAL


@pytest.mark.asyncio
async def test_cancel_in_the_diff_screen_keeps_the_file(global_path: Path) -> None:
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        await open_entry(pilot, ("target", "b"))
        await set_field(pilot, "model", "m2")
        await pilot.press("s")
        await settle(pilot)
        assert isinstance(app.screen, DiffScreen)
        assert '-model = "m"' in app.screen.diff and '+model = "m2"' in app.screen.diff
        await pilot.press("n")
        await settle(pilot)
        assert text(pilot, "#config-message") == "Save cancelled."
    assert global_path.read_text(encoding="utf-8") == GLOBAL


@pytest.mark.asyncio
async def test_change_on_disk_after_load_is_a_revision_conflict(global_path: Path) -> None:
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        await open_entry(pilot, ("target", "b"))
        await set_field(pilot, "model", "m2")
        global_path.write_text(GLOBAL + "\n# edited elsewhere\n", encoding="utf-8")
        await pilot.press("s")
        await settle(pilot)
        await pilot.press("y")
        await settle(pilot)
        assert "changed on disk" in text(pilot, "#config-message")
    assert global_path.read_text(encoding="utf-8").endswith("# edited elsewhere\n")


@pytest.mark.asyncio
async def test_missing_global_file_is_read_only_with_a_hint(global_path: Path) -> None:
    global_path.unlink()
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(ConfigPane)
        assert (pane.status, pane.read_only) == ("missing", True)
        assert global_path.as_posix() in text(pilot, "#config-message")


@pytest.mark.asyncio
async def test_toml_syntax_error_shows_line_and_column(global_path: Path) -> None:
    global_path.write_text("schema_version = 4\nbroken = [\n", encoding="utf-8")
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(ConfigPane)
        assert (pane.status, pane.read_only) == ("syntax error", True)
        message = text(pilot, "#config-message")
        assert "TOML error at line" in message and "column" in message


@pytest.mark.asyncio
async def test_delete_lists_the_entries_that_name_the_target(global_path: Path) -> None:
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = await open_entry(pilot, ("target", "a"))
        await pilot.press("d")
        await settle(pilot)
        assert isinstance(app.screen, ConfirmScreen)
        assert "profiles.base.worker-implement" in app.screen.question
        await pilot.press("y")
        await settle(pilot)
        assert "a" not in pane.document.target_ids()
        assert pane.dirty


@pytest.mark.asyncio
async def test_quit_with_unsaved_edits_asks_first(global_path: Path) -> None:
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        await open_entry(pilot, ("target", "b"))
        await set_field(pilot, "model", "m2")
        await pilot.press("q")
        await settle(pilot)
        assert isinstance(app.screen, ConfirmScreen)
        await pilot.press("n")
        await settle(pilot)
        assert app.is_running
        await pilot.press("q")
        await settle(pilot)
        await pilot.press("y")
        await pilot.pause()
    assert app.return_code == 0
    assert global_path.read_text(encoding="utf-8") == GLOBAL


@pytest.mark.asyncio
async def test_first_project_save_creates_the_file(global_path: Path, tmp_path: Path) -> None:
    root = repository(tmp_path)
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(ConfigPane)
        pane.query_one("#config-tree", Tree).focus()
        await pilot.press("p")
        await settle(pilot)
        assert isinstance(app.screen, ProjectScreen)
        app.screen.query_one("#project-path", Input).value = str(root)
        app.screen.query_one("#project-path", Input).focus()
        await pilot.press("enter")
        await settle(pilot)
        assert pane.root == root.resolve()
        assert pane.status == "new file"
        tree = pane.query_one("#config-tree", Tree)
        tree.focus()
        tree.move_cursor(pane._node(("profiles", "")))
        await pilot.press("n")
        await pilot.press(*"base", "enter")
        await settle(pilot)
        await set_field(pilot, "worker-implement", '["b"]')
        await pilot.press("s")
        await settle(pilot)
        assert isinstance(app.screen, DiffScreen)
        await pilot.press("y")
        await settle(pilot)
        assert "Saved." in text(pilot, "#config-message")
    path = root / ".refract" / "config.toml"
    merged = load_project_config(root, load_config(global_path))
    assert path.is_file()
    assert merged.profiles["base"]["worker-implement"].targets == ("b",)


@pytest.mark.asyncio
async def test_typed_path_outside_git_shows_invalid_path(
    global_path: Path, tmp_path: Path
) -> None:
    outside = tmp_path / "not-a-repo"
    outside.mkdir()
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        pane = app.query_one(ConfigPane)
        pane.query_one("#config-tree", Tree).focus()
        await pilot.press("p")
        await settle(pilot)
        app.screen.query_one("#project-path", Input).value = str(outside)
        app.screen.query_one("#project-path", Input).focus()
        await pilot.press("enter")
        await settle(pilot)
        assert pane.root is None
        assert "Project path is not inside a Git repository." in text(pilot, "#config-message")


@pytest.mark.asyncio
async def test_profile_form_shows_keeps_and_validates_reasoning(global_path: Path) -> None:
    with_reasoning = GLOBAL.replace(
        'code-review = ["a"]',
        'code-review = { targets = ["a"], timeout_s = 60, reasoning = "high" }',
    )
    global_path.write_text(with_reasoning, encoding="utf-8")
    app = make_app()
    async with app.run_test(size=SIZE) as pilot:
        await settle(pilot)
        await open_entry(pilot, ("profile", "base"))
        review_field = app.query_one("#field-code-review", Input)
        assert 'reasoning = "high"' in review_field.value

        # Edit targets and timeout_s on an entry with reasoning: keep reasoning.
        await set_field(
            pilot,
            "code-review",
            '{ targets = ["b"], timeout_s = 90, reasoning = "high" }',
        )
        # Add reasoning to a plain list entry.
        await set_field(pilot, "general", '{ targets = ["b"], reasoning = "low" }')
        await pilot.press("s")
        await settle(pilot)
        assert isinstance(app.screen, DiffScreen)
        await pilot.press("y")
        await settle(pilot)
        assert "Saved." in text(pilot, "#config-message")

        loaded = load_config(global_path)
        assert loaded.profiles["base"]["code-review"].targets == ("b",)
        assert loaded.profiles["base"]["code-review"].timeout_s == 90
        assert loaded.profiles["base"]["code-review"].reasoning == "high"
        assert loaded.profiles["base"]["general"].targets == ("b",)
        assert loaded.profiles["base"]["general"].reasoning == "low"

        # Update reasoning in place.
        await open_entry(pilot, ("profile", "base"))
        await set_field(
            pilot,
            "code-review",
            '{ targets = ["b"], timeout_s = 90, reasoning = "medium" }',
        )
        await pilot.press("s")
        await settle(pilot)
        assert isinstance(app.screen, DiffScreen)
        await pilot.press("y")
        await settle(pilot)
        assert load_config(global_path).profiles["base"]["code-review"].reasoning == "medium"

        # Invalid reasoning blocks save and keeps the file unchanged.
        saved_text = global_path.read_text(encoding="utf-8")
        await open_entry(pilot, ("profile", "base"))
        await set_field(
            pilot,
            "code-review",
            '{ targets = ["b"], timeout_s = 90, reasoning = "turbo" }',
        )
        await pilot.press("s")
        await settle(pilot)
        assert not isinstance(app.screen, DiffScreen)
        assert "reasoning" in text(pilot, "#config-message")
        assert app.focused is not None and app.focused.id == "field-code-review"
    assert global_path.read_text(encoding="utf-8") == saved_text
