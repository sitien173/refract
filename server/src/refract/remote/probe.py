"""Which backends a remote host has, probed over SSH and cached per host and config revision."""

from __future__ import annotations

import time
from collections.abc import Iterable
from dataclasses import dataclass

from refract.config.models import DaemonConfig, RemoteHostConfig
from refract.remote.paths import parse_remote_path
from refract.remote.transport import RemoteError, call

PROBE_TTL_S = 600.0


@dataclass(frozen=True, slots=True)
class BackendProbe:
    present: bool
    reason: str = ""
    path: str = ""


class ProbeCache:
    """A probe result lives 10 minutes; a failed probe is kept for lookups but probed again on the next refresh."""

    def __init__(self, *, ttl_s: float = PROBE_TTL_S) -> None:
        self._ttl_s = ttl_s
        # The frozen host config is the key, so a config change probes again.
        self._entries: dict[tuple[RemoteHostConfig, str], tuple[float, BackendProbe]] = {}

    async def refresh(self, remote: RemoteHostConfig, backends: Iterable[str]) -> None:
        now = time.monotonic()
        due = sorted({name for name in backends if self._entries.get((remote, name), (0.0,))[0] <= now})
        if not due:
            return
        try:
            result = await call(remote, "probe", {"backends": due}, timeout_s=60)
        except RemoteError as exc:
            for name in due:
                self._entries[(remote, name)] = (now, BackendProbe(False, str(exc) if exc.code == "python_missing" else f"Host {remote.id} is unreachable: {exc.code}"))
            return
        found = result.get("backends")
        found = found if isinstance(found, dict) else {}
        for name in due:
            info = found.get(name)
            info = info if isinstance(info, dict) else {}
            present = bool(info.get("present"))
            reason = "" if present else f"{name} is not on PATH on {remote.id}"
            self._entries[(remote, name)] = (now + self._ttl_s, BackendProbe(present, reason, str(info.get("path") or "")))

    def cached(self, remote: RemoteHostConfig, backend: str) -> BackendProbe | None:
        entry = self._entries.get((remote, backend))
        return entry[1] if entry else None

    async def host_for(self, config: DaemonConfig, root: str, backends: Iterable[str]) -> RemoteHostConfig | None:
        """The host of a remote project root, probed for `backends`; None for a local root."""
        address = parse_remote_path(root)
        if address is None:
            return None
        remote = config.remote_host(address.host)
        await self.refresh(remote, backends)
        return remote

    def reasons(self, remote: RemoteHostConfig | None, backends: Iterable[str]) -> str:
        """Why the last probes of `remote` rule out `backends`, joined; empty for a local project."""
        probes = [self.cached(remote, name) for name in dict.fromkeys(backends)] if remote else []
        return "; ".join(dict.fromkeys(probe.reason for probe in probes if probe is not None and probe.reason))

    async def backend_available(self, remote: RemoteHostConfig, backend: str) -> tuple[bool, str]:
        await self.refresh(remote, (backend,))
        probe = self.cached(remote, backend) or BackendProbe(False, f"{backend} was not probed on {remote.id}")
        return probe.present, probe.reason


__all__ = ["BackendProbe", "ProbeCache"]
