"""Edit Refract config TOML in place with tomlkit.

The TUI and the config tools import this module. Startup code never imports it, so tomlkit
loads only when a config edit runs. Edits change values in place where they can, so comments
and layout outside an edited value stay as they are.
"""

from __future__ import annotations

from typing import Any

import tomlkit
from tomlkit.container import Container
from tomlkit.exceptions import ParseError
from tomlkit.items import AoT, Array, InlineTable, Item, Table
from tomlkit.toml_document import TOMLDocument

from refract.config.models import is_valid_agent_name

BOM = b"\xef\xbb\xbf"
SECTIONS = ("daemon", "logging", "notifications")


class DocumentError(Exception):
    """The bytes are not UTF-8 TOML. `line` and `col` are 1-based when known."""

    def __init__(self, message: str, line: int | None = None, col: int | None = None) -> None:
        super().__init__(message)
        self.line = line
        self.col = col


class EditError(Exception):
    """An edit that the document cannot take, such as a duplicate id."""


def parse_literal(text: str) -> Any:
    """Parse one TOML value written inline, such as `["a", "b"]` or `{ KEY = "v" }`."""
    try:
        return tomlkit.parse(f"v = {text}")["v"].unwrap()  # type: ignore[union-attr]
    except ParseError as exc:
        raise EditError(f"Not a TOML value: {text}") from exc


def literal(value: Any) -> str:
    """Write one value as an inline TOML literal."""
    if isinstance(value, dict):
        table = tomlkit.inline_table()
        table.update(value)
        return table.as_string().strip()
    return tomlkit.item(value).as_string()


class ConfigDocument:
    """One config file held as a tomlkit document with its BOM and line ending."""

    def __init__(self, document: TOMLDocument, *, bom: bool = False, newline: str = "\n") -> None:
        self.document = document
        self.bom = bom
        self.newline = newline

    @classmethod
    def parse(cls, data: bytes) -> ConfigDocument:
        bom = data.startswith(BOM)
        try:
            text = data[len(BOM) if bom else 0 :].decode("utf-8")
        except UnicodeDecodeError as exc:
            raise DocumentError(f"The file is not valid UTF-8 at byte {exc.start}.") from exc
        try:
            document = tomlkit.parse(text)
        except ParseError as exc:
            raise DocumentError(str(exc), exc.line, exc.col) from exc
        return cls(document, bom=bom, newline="\r\n" if "\r\n" in text else "\n")

    def dumps(self) -> bytes:
        text = self.document.as_string()
        if self.newline == "\r\n":
            text = text.replace("\r\n", "\n").replace("\n", "\r\n")
        return (BOM if self.bom else b"") + text.encode("utf-8")

    # Targets

    def _targets(self) -> AoT | Array | None:
        targets = self.document.get("targets")
        return targets if isinstance(targets, (AoT, Array)) else None

    def target_ids(self) -> list[str]:
        return [str(entry.get("id")) for entry in self._targets() or () if isinstance(entry, dict)]

    def _target(self, target_id: str) -> Table | InlineTable:
        for entry in self._targets() or ():
            if isinstance(entry, (Table, InlineTable)) and entry.get("id") == target_id:
                return entry
        raise EditError(f"No target has id {target_id!r}.")

    def get_target(self, target_id: str) -> dict[str, Any]:
        return self._target(target_id).unwrap()

    def set_target_value(self, target_id: str, key: str, value: Any) -> None:
        """Set one target key. A value of None removes the key."""
        if key == "id" and value != target_id and value in self.target_ids():
            raise EditError(f"A target with id {value!r} already exists.")
        _set(self._target(target_id), key, value)

    def add_target(self, values: dict[str, Any]) -> None:
        target_id = values.get("id")
        if not isinstance(target_id, str) or not target_id:
            raise EditError("A target needs a non-empty id.")
        if target_id in self.target_ids():
            raise EditError(f"A target with id {target_id!r} already exists.")
        targets = self._targets()
        if isinstance(targets, Array):
            entry = tomlkit.inline_table()
            entry.update(values)
            targets.append(entry)
            return
        table = tomlkit.table()
        for key, value in values.items():
            table[key] = _item(value)
        table.add(tomlkit.nl())
        if targets is None:
            self.document["targets"] = tomlkit.aot()
            targets = self.document["targets"]  # type: ignore[assignment]
        targets.append(table)  # type: ignore[union-attr]

    def clone_target(self, source_id: str, new_id: str) -> None:
        values = self.get_target(source_id)
        values["id"] = new_id
        self.add_target(values)

    def delete_target(self, target_id: str) -> None:
        targets = self._targets()
        for index, entry in enumerate(targets or ()):
            if isinstance(entry, dict) and entry.get("id") == target_id:
                del targets[index]  # type: ignore[index]
                if not len(targets):  # type: ignore[arg-type]
                    del self.document["targets"]
                return
        raise EditError(f"No target has id {target_id!r}.")

    # Profiles

    def _profiles(self, create: bool = False) -> Table | InlineTable | None:
        profiles = self.document.get("profiles")
        if profiles is None and create:
            self.document["profiles"] = tomlkit.table(is_super_table=True)
            profiles = self.document["profiles"]
        return profiles if isinstance(profiles, (Table, InlineTable)) else None

    def profile_ids(self) -> list[str]:
        return list((self._profiles() or {}).keys())

    def _profile(self, profile_id: str) -> Table | InlineTable:
        profile = (self._profiles() or {}).get(profile_id)
        if not isinstance(profile, (Table, InlineTable)):
            raise EditError(f"No profile has id {profile_id!r}.")
        return profile

    def get_profile(self, profile_id: str) -> dict[str, Any]:
        return self._profile(profile_id).unwrap()

    def add_profile(self, profile_id: str, values: dict[str, Any] | None = None) -> None:
        if not profile_id:
            raise EditError("A profile needs a non-empty id.")
        profiles = self._profiles(create=True)
        if profile_id in profiles:  # type: ignore[operator]
            raise EditError(f"A profile with id {profile_id!r} already exists.")
        table = tomlkit.table()
        for key, value in (values or {}).items():
            table[key] = _item(value)
        profiles[profile_id] = table  # type: ignore[index]

    def clone_profile(self, source_id: str, new_id: str) -> None:
        self.add_profile(new_id, self.get_profile(source_id))

    def delete_profile(self, profile_id: str) -> None:
        self._profile(profile_id)
        profiles = self._profiles()
        del profiles[profile_id]  # type: ignore[union-attr]
        if not profiles:
            del self.document["profiles"]

    def set_profile_extends(self, profile_id: str, parent: str | None) -> None:
        _set(self._profile(profile_id), "extends", parent)

    def set_profile_agent(
        self,
        profile_id: str,
        agent: str,
        targets: list[str] | None,
        timeout_s: int | None = None,
        reasoning: str | None = None,
    ) -> None:
        """Set an agent selection and keep its TOML shape where the new value allows it.

        A string stays a string for one target. A list stays a list. A table keeps its
        table and changes `targets`, `timeout_s`, and `reasoning` in place. None removes
        the agent key.
        """
        if agent == "extends" or (targets is not None and not is_valid_agent_name(agent)):
            raise EditError(f"Invalid agent name {agent!r}.")
        profile = self._profile(profile_id)
        if targets is None:
            _set(profile, agent, None)
            return
        reasoning = reasoning or None
        current = profile.get(agent)
        if isinstance(current, (Table, InlineTable)):
            _set_array(current, "targets", targets)
            _set(current, "timeout_s", timeout_s)
            _set(current, "reasoning", reasoning)
        elif timeout_s is not None or reasoning is not None:
            entry: dict[str, Any] = {"targets": targets}
            if timeout_s is not None:
                entry["timeout_s"] = timeout_s
            if reasoning is not None:
                entry["reasoning"] = reasoning
            profile[agent] = _item(entry)
        elif isinstance(current, str) and len(targets) == 1:
            profile[agent] = targets[0]
        else:
            _set_array(profile, agent, targets)

    # Sections

    def get_section(self, name: str) -> dict[str, Any]:
        section = self.document.get(name)
        return section.unwrap() if isinstance(section, (Table, InlineTable)) else {}

    def set_section_value(self, name: str, key: str, value: Any) -> None:
        """Set one key of [daemon], [logging], or [notifications]. None removes the key."""
        if name not in SECTIONS:
            raise EditError(f"Unknown section {name!r}.")
        section = self.document.get(name)
        if section is None:
            if value is None:
                return
            self.document[name] = tomlkit.table()
            section = self.document[name]
        _set(section, key, value)

    # References

    def target_references(self, target_id: str) -> list[str]:
        """Each `profiles.<id>.<agent>` that selects the target."""
        found: list[str] = []
        for profile_id in self.profile_ids():
            profile = self.get_profile(profile_id)
            for agent_name, selection in profile.items():
                if agent_name != "extends" and target_id in _selection_targets(selection):
                    found.append(f"profiles.{profile_id}.{agent_name}")
        return found

    def agent_references(self, agent: str) -> list[str]:
        """Each `profiles.<id>.<agent>` key that names the agent."""
        return [f"profiles.{profile_id}.{agent}" for profile_id in self.profile_ids() if agent in self.get_profile(profile_id)]

    def profile_references(self, profile_id: str) -> list[str]:
        """Each `profiles.<id>.extends` and `daemon.default_profile` that names the profile."""
        found = [
            f"profiles.{other}.extends"
            for other in self.profile_ids()
            if other != profile_id and self.get_profile(other).get("extends") == profile_id
        ]
        if self.get_section("daemon").get("default_profile") == profile_id:
            found.append("daemon.default_profile")
        return found


def _selection_targets(selection: Any) -> list[str]:
    if isinstance(selection, str):
        return [selection]
    if isinstance(selection, list):
        return [str(item) for item in selection]
    if isinstance(selection, dict):
        return _selection_targets(selection.get("targets"))
    return []


def _item(value: Any) -> Item:
    """Nested tables inside a table entry are written inline, as the example config does."""
    if isinstance(value, dict):
        table = tomlkit.inline_table()
        table.update(value)
        return table
    return tomlkit.item(value)


def _set(container: Table | InlineTable | Container, key: str, value: Any) -> None:
    if value is None:
        if key in container:
            del container[key]
        return
    current = container.get(key)
    if isinstance(value, list) and isinstance(current, Array):
        _set_array(container, key, value)
    elif isinstance(value, dict) and isinstance(current, (Table, InlineTable)):
        for old in [old for old in current if old not in value]:
            del current[old]
        for inner, inner_value in value.items():
            _set(current, inner, inner_value)
    elif current is not None and current.unwrap() == value:  # type: ignore[union-attr]
        return
    else:
        container[key] = _item(value)


def _set_array(container: Table | InlineTable | Container, key: str, values: list[Any]) -> None:
    """Change an existing array in place so its layout stays, or write a new one."""
    current = container.get(key)
    if isinstance(current, Array):
        if current.unwrap() != values:
            current.clear()
            current.extend(values)
        return
    container[key] = tomlkit.item(values)


__all__ = [
    "SECTIONS",
    "ConfigDocument",
    "DocumentError",
    "EditError",
    "literal",
    "parse_literal",
]
