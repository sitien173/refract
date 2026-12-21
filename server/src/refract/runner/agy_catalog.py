"""Read, parse, cache, and resolve model variants from `agy models`."""

from __future__ import annotations

import shutil
import subprocess
import threading
import time
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, replace
from types import MappingProxyType

from refract.config.reasoning import BACKEND_REASONING_VALUES
from refract.logging_setup import get_logger
from refract.models import OrchestrationError
from refract.runner.planning import ExecutionPlan
from refract.runner.processes import kill_process_tree, prepare_command, process_group_kwargs

log = get_logger("agy_catalog")

CATALOG_TIMEOUT_S = 30.0
CATALOG_TTL_S = 3600.0
INVALID_MODEL_MARKER = "invalid model selection"

_LEVEL_ORDER = BACKEND_REASONING_VALUES["agy"]
_DISPLAY_LEVEL_SUFFIXES: tuple[tuple[str, str], ...] = (
    (" (Low)", "low"),
    (" (Medium)", "medium"),
    (" (High)", "high"),
    (" (XHigh)", "xhigh"),
)
_ID_LEVEL_SUFFIXES: tuple[tuple[str, str], ...] = (
    ("-low", "low"),
    ("-medium", "medium"),
    ("-high", "high"),
    ("-xhigh", "xhigh"),
)

type CatalogRunner = Callable[[float], str]
type Clock = Callable[[], float]


class AgyCatalogError(RuntimeError):
    """Raised when Refract cannot read a usable model catalog from `agy models`."""


class NeedsAgyCatalog(Exception):
    """Internal signal to release the admission lock before reading `agy models`."""


@dataclass(slots=True, frozen=True)
class VariantResolution:
    """Result of resolving an agy target model and reasoning level against the catalog."""

    variant: str | None
    available_levels: tuple[str, ...]


@dataclass(slots=True, frozen=True)
class AgyCatalog:
    """Parsed `(id, display)` model pairs returned by `agy models`."""

    entries: tuple[tuple[str, str], ...]

    def resolve(self, model: str, level: str) -> VariantResolution:
        return resolve_variant(self.entries, model, level)


def _strip_suffix(name: str, suffixes: tuple[tuple[str, str], ...]) -> tuple[str, str]:
    for suffix, level in suffixes:
        if name.endswith(suffix) and len(name) > len(suffix):
            return name[: -len(suffix)], level
    return name, ""


def parse_catalog(text: str) -> tuple[tuple[str, str], ...]:
    """Parse `<id>\\t<display>` lines from `agy models`, skipping lines without a tab."""
    entries: list[tuple[str, str]] = []
    for line in text.splitlines():
        if "\t" not in line:
            continue
        model_id, display = line.split("\t", 1)
        model_id = model_id.strip()
        display = display.strip()
        if model_id and display:
            entries.append((model_id, display))
    return tuple(entries)


def split_model_level(model: str) -> tuple[str, str]:
    """Split an agy model name into `(base, level)` when a recognized level suffix is present."""
    base, level = _strip_suffix(model, _DISPLAY_LEVEL_SUFFIXES)
    if level:
        return base, level
    return _strip_suffix(model, _ID_LEVEL_SUFFIXES)


def base_model_name(model: str) -> str:
    """Return `model` with any recognized agy reasoning level suffix removed."""
    return split_model_level(model)[0]


def _ordered_levels(variants: Mapping[str, str]) -> tuple[str, ...]:
    return tuple(level for level in _LEVEL_ORDER if level in variants)


def _variants_by_base(
    entries: Sequence[tuple[str, str]],
    *,
    index: int,
    suffixes: tuple[tuple[str, str], ...],
    base: str,
) -> dict[str, str]:
    variants: dict[str, str] = {}
    for entry in entries:
        candidate = entry[index]
        candidate_base, candidate_level = _strip_suffix(candidate, suffixes)
        if candidate_level and candidate_base == base and candidate_level not in variants:
            variants[candidate_level] = candidate
    return variants


def resolve_variant(
    entries: Sequence[tuple[str, str]], model: str, level: str
) -> VariantResolution:
    """Resolve `model` to the catalog entry matching its base and form for `level`."""
    if not model:
        return VariantResolution(variant=None, available_levels=())
    display_base, display_level = _strip_suffix(model, _DISPLAY_LEVEL_SUFFIXES)
    if display_level:
        variants = _variants_by_base(
            entries, index=1, suffixes=_DISPLAY_LEVEL_SUFFIXES, base=display_base
        )
        return VariantResolution(variants.get(level), _ordered_levels(variants))
    id_base, id_level = _strip_suffix(model, _ID_LEVEL_SUFFIXES)
    if id_level:
        variants = _variants_by_base(
            entries, index=0, suffixes=_ID_LEVEL_SUFFIXES, base=id_base
        )
        return VariantResolution(variants.get(level), _ordered_levels(variants))
    id_variants = _variants_by_base(entries, index=0, suffixes=_ID_LEVEL_SUFFIXES, base=model)
    if id_variants:
        return VariantResolution(id_variants.get(level), _ordered_levels(id_variants))
    display_variants = _variants_by_base(
        entries, index=1, suffixes=_DISPLAY_LEVEL_SUFFIXES, base=model
    )
    return VariantResolution(display_variants.get(level), _ordered_levels(display_variants))


def _decode_output(data: bytes | str) -> str:
    return data.decode("utf-8", errors="replace") if isinstance(data, bytes) else data


def run_agy_command(
    args: Sequence[str], *, timeout_s: float
) -> tuple[int, str, str] | None:
    """Run ``agy`` with literal ``args``; return ``(code, stdout, stderr)`` or ``None`` if absent."""
    executable = shutil.which("agy")
    if executable is None:
        return None
    argv = [executable, *args]
    try:
        argv = prepare_command(argv)
    except OSError:
        # Standalone .cmd/.bat shims without a companion .ps1 are safe with fixed literal args.
        pass
    with subprocess.Popen(
        argv,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        shell=False,
        **process_group_kwargs(),
    ) as process:
        try:
            stdout_data, stderr_data = process.communicate(timeout=timeout_s)
        except subprocess.TimeoutExpired:
            kill_process_tree(process.pid)
            try:
                process.communicate(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.communicate()
            raise
        returncode = process.returncode
    return returncode, _decode_output(stdout_data), _decode_output(stderr_data)


def _run_agy_models(timeout_s: float = CATALOG_TIMEOUT_S) -> str:
    try:
        result = run_agy_command(("models",), timeout_s=timeout_s)
    except subprocess.TimeoutExpired as exc:
        raise AgyCatalogError(
            f"agy models timed out after {timeout_s:g}s."
        ) from exc
    except OSError as exc:
        raise AgyCatalogError(f"Failed to run agy models: {exc}") from exc
    if result is None:
        raise AgyCatalogError("agy executable was not found on PATH.")
    returncode, stdout_text, stderr_text = result
    if returncode != 0:
        stderr_clean = stderr_text.strip()
        first_line = stderr_clean.splitlines()[0] if stderr_clean else ""
        detail = f": {first_line}" if first_line else ""
        raise AgyCatalogError(f"agy models exited with code {returncode}{detail}.")
    return stdout_text


class AgyCatalogCache:
    """Thread-safe TTL cache for the parsed `agy models` catalog."""

    def __init__(
        self,
        *,
        ttl_s: float = CATALOG_TTL_S,
        timeout_s: float = CATALOG_TIMEOUT_S,
        clock: Clock = time.monotonic,
        runner: CatalogRunner | None = None,
    ) -> None:
        self._lock = threading.Lock()
        self._ttl_s = ttl_s
        self._timeout_s = timeout_s
        self._clock = clock
        self._runner = runner or _run_agy_models
        self._catalog: AgyCatalog | None = None
        self._loaded_at = 0.0
        self._generation = 0

    def get_cached(self) -> AgyCatalog | None:
        """Return the cached catalog when fresh, or `None` without running `agy`."""
        with self._lock:
            if self._catalog is None:
                return None
            if (self._clock() - self._loaded_at) >= self._ttl_s:
                return None
            return self._catalog

    def load(self) -> AgyCatalog:
        """Return the cached catalog when fresh, otherwise run `agy models` and cache it."""
        with self._lock:
            if self._catalog is not None and (self._clock() - self._loaded_at) < self._ttl_s:
                return self._catalog
            generation = self._generation
            runner = self._runner
            timeout_s = self._timeout_s
        output = runner(timeout_s)
        entries = parse_catalog(output)
        if not entries:
            raise AgyCatalogError("agy models returned no model entries.")
        catalog = AgyCatalog(entries)
        with self._lock:
            if self._generation == generation:
                self._catalog = catalog
                self._loaded_at = self._clock()
        return catalog

    def clear(self) -> None:
        """Drop any cached catalog so the next lookup refreshes from `agy models`."""
        with self._lock:
            self._catalog = None
            self._loaded_at = 0.0
            self._generation += 1

    def reset(
        self,
        *,
        clock: Clock = time.monotonic,
        runner: CatalogRunner | None = None,
        ttl_s: float = CATALOG_TTL_S,
        timeout_s: float = CATALOG_TIMEOUT_S,
    ) -> None:
        """Clear cached entries and replace cache settings, primarily for tests."""
        with self._lock:
            self._catalog = None
            self._loaded_at = 0.0
            self._generation += 1
            self._clock = clock
            self._runner = runner or _run_agy_models
            self._ttl_s = ttl_s
            self._timeout_s = timeout_s


_DEFAULT_CACHE = AgyCatalogCache()


def get_cached_catalog() -> AgyCatalog | None:
    return _DEFAULT_CACHE.get_cached()


def load_catalog() -> AgyCatalog:
    return _DEFAULT_CACHE.load()


def clear_cache() -> None:
    _DEFAULT_CACHE.clear()


def reset_cache(
    *,
    clock: Clock = time.monotonic,
    runner: CatalogRunner | None = None,
    ttl_s: float = CATALOG_TTL_S,
    timeout_s: float = CATALOG_TIMEOUT_S,
) -> None:
    _DEFAULT_CACHE.reset(clock=clock, runner=runner, ttl_s=ttl_s, timeout_s=timeout_s)


def review_identity(backend: str, model: str) -> tuple[str, str]:
    """Return the `(backend, model)` identity used for `review_of` independence checks."""
    return (backend, base_model_name(model)) if backend == "agy" else (backend, model)


def load_catalog_or_unavailable() -> AgyCatalog:
    """Load the agy catalog or raise `OrchestrationError(code='targets_unavailable', retry_after_s=60)`."""
    try:
        return load_catalog()
    except AgyCatalogError as exc:
        raise OrchestrationError(
            f"Cannot read agy model catalog: {exc}",
            code="targets_unavailable",
            next_action="Ensure agy is installed and responsive, then retry.",
            retry_after_s=60,
        ) from exc


def run_with_catalog[T](call: Callable[[AgyCatalog | None], T]) -> T:
    """Invoke `call` and, on `NeedsAgyCatalog`, load the catalog outside the caller's lock and retry once."""
    try:
        return call(None)
    except NeedsAgyCatalog:
        return call(load_catalog_or_unavailable())


def resolve_target_variants(
    agy_targets: Sequence[tuple[str, str, str]], catalog: AgyCatalog | None
) -> tuple[Mapping[str, str], frozenset[str]]:
    """Resolve `(target_id, model, level)` entries against a cached or provided agy catalog."""
    if not agy_targets:
        return MappingProxyType({}), frozenset()
    resolved = catalog if catalog is not None else get_cached_catalog()
    if resolved is None:
        raise NeedsAgyCatalog
    overrides: dict[str, str] = {}
    missing: set[str] = set()
    for target_id, model, level in agy_targets:
        match = resolved.resolve(model, level)
        if match.variant is None:
            if not match.available_levels:
                clear_cache()
                if catalog is None:
                    raise NeedsAgyCatalog
                missing.add(target_id)
                log.warning(
                    "Agy catalog has no entry for target %s model %s", target_id, model,
                    extra={"event": "agy_catalog.model_missing", "target_id": target_id, "model": model},
                )
                continue
            levels = ", ".join(match.available_levels) or "none"
            raise OrchestrationError(
                f"Agy target {target_id!r} model {model!r} has no variant for reasoning {level!r}; "
                f"catalog levels: {levels}.",
                code="invalid_request",
                next_action="Pick one of the catalog reasoning levels or choose another profile.",
            )
        overrides[target_id] = match.variant
    return MappingProxyType(overrides), frozenset(missing)


MAX_LISTED_MODELS = 12


def catalog_models(catalog: AgyCatalog) -> tuple[str, ...]:
    """The catalog's models without level suffixes, as `<id base> (<display base>)`, in catalog order."""
    models: list[str] = []
    for model_id, display in catalog.entries:
        name = f"{base_model_name(model_id)} ({base_model_name(display)})"
        if name not in models:
            models.append(name)
    return tuple(models)


def drop_missing_targets(
    plan: ExecutionPlan, missing: frozenset[str], catalog: AgyCatalog | None = None,
) -> ExecutionPlan:
    remaining = tuple(candidate for candidate in plan.targets if candidate.id not in missing)
    if not remaining:
        names = ", ".join(f"{candidate.id!r} model {candidate.model!r}" for candidate in plan.targets)
        listed = catalog_models(catalog) if catalog is not None else ()
        shown = ", ".join(listed[:MAX_LISTED_MODELS]) + (", ..." if len(listed) > MAX_LISTED_MODELS else "")
        catalog_note = f" Catalog models: {shown}." if listed else ""
        raise OrchestrationError(
            f"The agy model catalog has no entry for these models: {names}.{catalog_note}",
            code="targets_unavailable", retry_after_s=60,
            next_action="Set the target model to a catalog model ID or name, or check that `agy models` "
            "lists the model, then retry after retry_after_s, or choose another profile.",
        )
    return replace(
        plan,
        selection=replace(plan.selection, targets=tuple(candidate.id for candidate in remaining)),
        targets=remaining,
        environment_targets=tuple(value for value in plan.environment_targets if value not in missing),
    )


def clear_cache_on_error(backend: str, outcome: str, error: str) -> bool:
    """Clear the catalog cache when an agy attempt fails with an invalid model selection error."""
    if backend == "agy" and outcome != "SUCCESS" and INVALID_MODEL_MARKER in error.lower():
        clear_cache()
        log.info(
            "Cleared agy model catalog cache after invalid model selection",
            extra={"event": "agy_catalog.cache_cleared"},
        )
        return True
    return False


__all__ = [
    "CATALOG_TIMEOUT_S",
    "CATALOG_TTL_S",
    "INVALID_MODEL_MARKER",
    "AgyCatalog",
    "AgyCatalogCache",
    "AgyCatalogError",
    "CatalogRunner",
    "Clock",
    "NeedsAgyCatalog",
    "VariantResolution",
    "base_model_name",
    "catalog_models",
    "clear_cache",
    "clear_cache_on_error",
    "get_cached_catalog",
    "load_catalog",
    "load_catalog_or_unavailable",
    "parse_catalog",
    "reset_cache",
    "resolve_target_variants",
    "resolve_variant",
    "review_identity",
    "run_agy_command",
    "run_with_catalog",
    "split_model_level",
]
