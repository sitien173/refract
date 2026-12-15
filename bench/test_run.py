"""Tests for bench/run.py. No test starts a model process."""

from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import re
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
import unittest
from pathlib import Path
from unittest import mock

import run
from run import Flag, Trial

_REAL_RUN = subprocess.run


def _rep(text: str, count: int) -> str:
    """Repeat text at run time, so the compiled test file holds no complete secret-like string."""
    return text * count


def _t(
    unit: str,
    arm: str,
    reward: float | None,
    *,
    layer: str = "layer2",
    infra: bool = False,
    tokens: int | None = None,
    seconds: float | None = None,
    turns: int | None = None,
) -> Trial:
    return Trial(layer, unit, arm, reward, infra, tokens, seconds, turns)


class NormalizedGainTest(unittest.TestCase):
    def test_gain_is_share_of_remaining_headroom(self) -> None:
        self.assertEqual(run.normalized_gain(0.75, 0.5), 0.5)

    def test_gain_is_none_when_without_is_one(self) -> None:
        self.assertIsNone(run.normalized_gain(0.5, 1.0))

    def test_gain_is_negative_when_skill_hurts(self) -> None:
        self.assertEqual(run.normalized_gain(0.25, 0.5), -0.5)


class SummarizeTest(unittest.TestCase):
    def setUp(self) -> None:
        self.trials = [
            _t("case1", "with", 1.0, layer="layer1"),
            _t("case1", "with", 0.0, layer="layer1"),
            _t("case1", "with", None, layer="layer1", infra=True),
            _t("case1", "without", 0.0, layer="layer1"),
            _t("case2", "with", None, layer="layer1", infra=True),
            _t("task1", "arm-a-plain", 0.5, tokens=100, seconds=10.0, turns=4),
            _t("task1", "arm-a-plain", 0.5, tokens=300, seconds=20.0, turns=6),
            _t("task1", "arm-b-inline", 1.0, tokens=200),
            _t("task1", "arm-b-inline", 1.0, tokens=400),
            _t("task1", "arm-c-external", 0.0),
            _t("task2", "arm-a-plain", 1.0),
            _t("task2", "arm-b-inline", 0.0),
            _t("task2", "arm-c-external", None, infra=True),
        ]
        self.summary = run.summarize(self.trials, "abc123", {"claude": "2.1.0"})

    def test_header_keys(self) -> None:
        self.assertEqual(self.summary["schema"], 1)
        self.assertEqual(self.summary["refract_sha"], "abc123")
        self.assertEqual(self.summary["versions"], {"claude": "2.1.0"})
        self.assertRegex(str(self.summary["created_at"]), r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d.*Z$")

    def test_layer1_means_leave_out_infra_trials(self) -> None:
        case1 = self.summary["layer1"]["case1"]  # type: ignore[index]
        self.assertEqual(case1, {"with": 0.5, "without": 0.0, "runs": 2, "infra": 1})

    def test_layer1_unit_with_only_infra_trials_has_null_mean(self) -> None:
        case2 = self.summary["layer1"]["case2"]  # type: ignore[index]
        self.assertIsNone(case2["with"])
        self.assertIsNone(case2["without"])
        self.assertEqual(case2["infra"], 1)

    def test_layer2_cell_values(self) -> None:
        cell = self.summary["layer2"]["task1"]["arm-a-plain"]  # type: ignore[index]
        self.assertEqual(
            cell,
            {
                "mean": 0.5,
                "pass_rate": 0.0,
                "trials": 2,
                "infra": 0,
                "tokens": 200.0,
                "seconds": 15.0,
                "turns": 5.0,
            },
        )

    def test_layer2_pass_means_reward_exactly_one(self) -> None:
        cell = self.summary["layer2"]["task1"]["arm-b-inline"]  # type: ignore[index]
        self.assertEqual(cell["pass_rate"], 1.0)
        self.assertEqual(cell["mean"], 1.0)

    def test_layer2_partial_reward_counts_in_the_mean_but_is_not_a_pass(self) -> None:
        trials = [_t("t", "arm-a-plain", 0.75), _t("t", "arm-a-plain", 1.0)]
        cell = run.summarize(trials, "s", {})["layer2"]["t"]["arm-a-plain"]  # type: ignore[index]
        self.assertEqual((cell["mean"], cell["pass_rate"]), (0.875, 0.5))

    def test_layer2_unknown_metrics_are_null(self) -> None:
        cell = self.summary["layer2"]["task1"]["arm-c-external"]  # type: ignore[index]
        self.assertEqual(cell["mean"], 0.0)
        self.assertIsNone(cell["tokens"])
        self.assertIsNone(cell["seconds"])
        self.assertIsNone(cell["turns"])

    def test_layer2_all_infra_cell_has_null_mean_and_pass_rate(self) -> None:
        cell = self.summary["layer2"]["task2"]["arm-c-external"]  # type: ignore[index]
        self.assertIsNone(cell["mean"])
        self.assertIsNone(cell["pass_rate"])
        self.assertEqual(cell["trials"], 0)
        self.assertEqual(cell["infra"], 1)

    def test_gain_uses_plain_arm_as_without(self) -> None:
        gain = self.summary["gain"]
        self.assertEqual(gain["task1"], {"arm-b-inline": 1.0, "arm-c-external": -1.0})  # type: ignore[index]

    def test_gain_is_null_when_plain_arm_is_perfect_or_arm_is_unknown(self) -> None:
        gain = self.summary["gain"]["task2"]  # type: ignore[index]
        self.assertIsNone(gain["arm-b-inline"])
        self.assertIsNone(gain["arm-c-external"])

    def test_aggregate_is_mean_of_task_means(self) -> None:
        aggregate = self.summary["aggregate"]
        self.assertEqual(aggregate["arm-a-plain"], 0.75)  # type: ignore[index]
        self.assertEqual(aggregate["arm-b-inline"], 0.5)  # type: ignore[index]
        self.assertEqual(aggregate["arm-c-external"], 0.0)  # type: ignore[index]

    def test_aggregate_is_null_without_any_mean(self) -> None:
        summary = run.summarize([_t("t", "arm-a-plain", None, infra=True)], "s", {})
        self.assertIsNone(summary["aggregate"]["arm-a-plain"])  # type: ignore[index]
        self.assertIsNone(summary["aggregate"]["arm-b-inline"])  # type: ignore[index]

    def test_empty_input_gives_empty_layers(self) -> None:
        summary = run.summarize([], "s", {})
        self.assertEqual(summary["layer1"], {})
        self.assertEqual(summary["layer2"], {})


def _l1(with_: float | None, infra: int = 0) -> dict[str, object]:
    return {"with": with_, "without": 0.0, "runs": 3, "infra": infra}


def _l2(mean: float | None, infra: int = 0) -> dict[str, object]:
    return {
        "mean": mean,
        "pass_rate": None,
        "trials": 3,
        "infra": infra,
        "tokens": None,
        "seconds": None,
        "turns": None,
    }


def _summary(
    layer1: dict[str, object] | None = None,
    layer2: dict[str, object] | None = None,
    aggregate: dict[str, float | None] | None = None,
) -> dict[str, object]:
    return {
        "schema": 1,
        "layer1": layer1 or {},
        "layer2": layer2 or {},
        "aggregate": aggregate or {},
    }


class CompareTest(unittest.TestCase):
    def test_flags_layer1_case_that_falls_from_one_to_two_thirds(self) -> None:
        flags = run.compare(_summary(layer1={"c": _l1(2 / 3)}), _summary(layer1={"c": _l1(1.0)}))
        self.assertEqual(flags, [Flag("layer1", "c", "with", 1.0, 2 / 3)])

    def test_does_not_flag_layer1_fall_of_point_two(self) -> None:
        flags = run.compare(_summary(layer1={"c": _l1(0.8)}), _summary(layer1={"c": _l1(1.0)}))
        self.assertEqual(flags, [])

    def test_skips_unit_with_two_infra_trials(self) -> None:
        current = _summary(layer1={"c": _l1(0.0, infra=2)})
        self.assertEqual(run.compare(current, _summary(layer1={"c": _l1(1.0)})), [])

    def test_skips_unit_when_baseline_has_two_infra_trials(self) -> None:
        baseline = _summary(layer1={"c": _l1(1.0, infra=2)})
        self.assertEqual(run.compare(_summary(layer1={"c": _l1(0.0)}), baseline), [])

    def test_keeps_unit_with_one_infra_trial(self) -> None:
        current = _summary(layer1={"c": _l1(0.0, infra=1)})
        self.assertEqual(len(run.compare(current, _summary(layer1={"c": _l1(1.0)}))), 1)

    def test_skips_null_values_and_missing_units(self) -> None:
        baseline = _summary(layer1={"a": _l1(None), "b": _l1(1.0), "gone": _l1(1.0)})
        current = _summary(layer1={"a": _l1(0.0), "b": _l1(None), "new": _l1(0.0)})
        self.assertEqual(run.compare(current, baseline), [])

    def test_does_not_flag_improvement(self) -> None:
        flags = run.compare(_summary(layer1={"c": _l1(1.0)}), _summary(layer1={"c": _l1(0.0)}))
        self.assertEqual(flags, [])

    def test_layer2_cell_drop_is_a_rerun_candidate_not_a_regression_flag(self) -> None:
        baseline = _summary(layer2={"t": {"arm-a-plain": _l2(1.0), "arm-b-inline": _l2(1.0)}})
        current = _summary(layer2={"t": {"arm-a-plain": _l2(0.9), "arm-b-inline": _l2(0.5)}})
        self.assertEqual(run.compare(current, baseline), [])
        self.assertEqual(
            run.layer2_drops(current, baseline), [Flag("layer2", "t", "arm-b-inline", 1.0, 0.5)]
        )

    def test_layer2_skips_cell_with_two_infra_trials(self) -> None:
        baseline = _summary(layer2={"t": {"arm-a-plain": _l2(1.0)}})
        current = _summary(layer2={"t": {"arm-a-plain": _l2(0.0, infra=2)}})
        self.assertEqual(run.layer2_drops(current, baseline), [])

    def test_flags_aggregate_fall_of_point_fifteen_for_arm_c(self) -> None:
        flags = run.compare(
            _summary(aggregate={"arm-c-external": 0.65}),
            _summary(aggregate={"arm-c-external": 0.8}),
        )
        self.assertEqual(flags, [Flag("aggregate", "aggregate", "arm-c-external", 0.8, 0.65)])

    def test_does_not_flag_aggregate_fall_of_point_one(self) -> None:
        flags = run.compare(
            _summary(aggregate={"arm-c-external": 0.7}),
            _summary(aggregate={"arm-c-external": 0.8}),
        )
        self.assertEqual(flags, [])

    def test_does_not_flag_aggregate_fall_of_point_14996(self) -> None:
        flags = run.compare(
            _summary(aggregate={"arm-b-inline": 0.85004}),
            _summary(aggregate={"arm-b-inline": 1.0}),
        )
        self.assertEqual(flags, [])

    def test_flags_aggregate_fall_of_point_fifteen_despite_float_error(self) -> None:
        self.assertLess(0.35 - 0.2, run.AGGREGATE_DROP)
        flags = run.compare(
            _summary(aggregate={"arm-b-inline": 0.2}),
            _summary(aggregate={"arm-b-inline": 0.35}),
        )
        self.assertEqual(flags, [Flag("aggregate", "aggregate", "arm-b-inline", 0.35, 0.2)])

    def test_aggregate_ignores_plain_arm_and_null(self) -> None:
        current = _summary(aggregate={"arm-a-plain": 0.0, "arm-b-inline": None})
        baseline = _summary(aggregate={"arm-a-plain": 1.0, "arm-b-inline": 1.0})
        self.assertEqual(run.compare(current, baseline), [])


class ScanSecretsTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def _file(self, name: str, text: str) -> Path:
        path = self.root / name
        path.write_text(text, encoding="utf-8")
        return path

    def test_reports_file_with_token_value(self) -> None:
        value = "x" * 20
        path = self._file("a.txt", f"log {value} end")
        result = run.scan_secrets([path], {"FOO_TOKEN": value})
        self.assertEqual(result, [(path, "FOO_TOKEN")])

    def test_reports_key_and_secret_suffixes(self) -> None:
        env = {"A_KEY": "k" * 16, "B_SECRET": "s" * 16}
        path = self._file("a.txt", "k" * 16 + " " + "s" * 16)
        reasons = sorted(reason for _, reason in run.scan_secrets([path], env))
        self.assertEqual(reasons, ["A_KEY", "B_SECRET"])

    def test_ignores_short_value_and_other_names(self) -> None:
        env = {"FOO_TOKEN": "x" * 15, "PLAIN": "y" * 30}
        path = self._file("a.txt", "x" * 15 + " " + "y" * 30)
        self.assertEqual(run.scan_secrets([path], env), [])

    def test_reports_anthropic_key_pattern(self) -> None:
        path = self._file("a.txt", "key=sk-ant-" + _rep("a1_-", 6))
        result = run.scan_secrets([path], {})
        self.assertEqual([r for _, r in result], ["sk-ant"])

    def test_reports_bearer_pattern(self) -> None:
        path = self._file("a.txt", "Authorization: Bearer " + _rep("ab.c-_", 4))
        result = run.scan_secrets([path], {})
        self.assertEqual([r for _, r in result], ["bearer"])

    def test_reports_no_clean_file(self) -> None:
        path = self._file("a.txt", "nothing here, Bearer short, sk-ant-short")
        self.assertEqual(run.scan_secrets([path], {"FOO_TOKEN": "z" * 20}), [])

    def test_reason_never_holds_the_secret_value(self) -> None:
        value = "q" * 24
        paths = [
            self._file("a.txt", value),
            self._file("b.txt", "sk-ant-" + _rep("z", 30)),
            self._file("c.txt", "Bearer " + _rep("y", 30)),
        ]
        for _, reason in run.scan_secrets(paths, {"FOO_TOKEN": value}):
            self.assertNotIn(value, reason)
            self.assertNotIn("zzzz", reason)
            self.assertNotIn("yyyy", reason)

    def test_reports_unreadable_file_and_scans_binary_bytes(self) -> None:
        binary = self.root / "b.bin"
        binary.write_bytes(b"\xff\xfe" + b"w" * 20)
        missing = self.root / "none.txt"
        result = run.scan_secrets([missing, binary], {"X_TOKEN": "w" * 20})
        self.assertEqual(result, [(missing, "unreadable"), (binary, "X_TOKEN")])

    def test_reports_file_that_raises_oserror_as_unreadable(self) -> None:
        path = self._file("a.txt", "clean")
        with mock.patch.object(Path, "read_bytes", side_effect=PermissionError("denied")):
            self.assertEqual(run.scan_secrets([path], {}), [(path, "unreadable")])

    def test_scans_with_surrogate_escaped_env_value(self) -> None:
        value = "\udcff" * 16
        path = self._file("a.bin", "x")
        path.write_bytes(b"\xff" * 16)
        result = run.scan_secrets([path], {"BIN_KEY": value})
        self.assertEqual(result, [(path, "BIN_KEY")])


class CheckPrerequisitesTest(unittest.TestCase):
    def _which(self, present: set[str]):
        return mock.patch.object(
            run.shutil,
            "which",
            side_effect=lambda n, path=None: f"/bin/{n}" if n in present else None,
        )

    def test_layer1_needs_claude(self) -> None:
        with self._which(set()):
            self.assertEqual(run.check_prerequisites("layer1", {}), ["claude"])
        with self._which({"claude"}):
            self.assertEqual(run.check_prerequisites("layer1", {}), [])

    def test_layer2_lists_every_missing_name(self) -> None:
        with self._which(set()):
            missing = run.check_prerequisites("layer2", {})
        self.assertEqual(missing, ["docker", "bench", "codex", "CLAUDE_CODE_OAUTH_TOKEN"])

    def test_layer2_passes_when_all_present(self) -> None:
        env = {"CLAUDE_CODE_OAUTH_TOKEN": "t"}
        with self._which({"docker", "bench", "codex"}):
            self.assertEqual(run.check_prerequisites("layer2", env), [])

    @unittest.skipIf(os.name == "nt", "Windows shutil.which ignores an extensionless script")
    def test_layer1_searches_the_path_in_env(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tool = Path(tmp) / "claude"
            tool.write_text("#!/bin/sh\n", encoding="utf-8")
            tool.chmod(0o755)
            self.assertEqual(run.check_prerequisites("layer1", {"PATH": tmp}), [])
        with tempfile.TemporaryDirectory() as empty:
            self.assertEqual(run.check_prerequisites("layer1", {"PATH": empty}), ["claude"])

    def test_which_gets_env_path_or_default_search(self) -> None:
        with mock.patch.object(run.shutil, "which", return_value="/x") as which:
            run.check_prerequisites("layer1", {"PATH": "/p"})
            which.assert_called_with("claude", path="/p")
            run.check_prerequisites("layer1", {})
            which.assert_called_with("claude", path=None)

    def test_layer2_empty_token_counts_as_missing(self) -> None:
        with self._which({"docker", "bench", "codex"}):
            result = run.check_prerequisites("layer2", {"CLAUDE_CODE_OAUTH_TOKEN": ""})
        self.assertEqual(result, ["CLAUDE_CODE_OAUTH_TOKEN"])


def _tree_digest(root: Path) -> dict[str, str]:
    return {
        str(p.relative_to(root)): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(root.rglob("*"))
        if p.is_file()
    }


class StagePluginTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.repo = self.root / "repo"
        (self.repo / "plugin" / "skills" / "a").mkdir(parents=True)
        (self.repo / "plugin" / "skills" / "a" / "SKILL.md").write_bytes(b"skill\r\n\xff")
        (self.repo / "plugin" / "plugin.json").write_text("{}", encoding="utf-8")
        self.cases = self.root / "cases"
        (self.cases / "c1" / "graders").mkdir(parents=True)
        (self.cases / "c1" / "prompt.md").write_text("hi", encoding="utf-8")
        (self.cases / "c1" / "graders" / "g.md").write_text("g", encoding="utf-8")

    def test_source_directory_stays_byte_identical(self) -> None:
        before = _tree_digest(self.repo)
        cases_before = _tree_digest(self.cases)
        run.stage_plugin(self.repo, self.cases, self.root / "stage")
        self.assertEqual(_tree_digest(self.repo), before)
        self.assertEqual(_tree_digest(self.cases), cases_before)

    def test_staged_copy_holds_plugin_files_and_cases_as_evals(self) -> None:
        staged = run.stage_plugin(self.repo, self.cases, self.root / "stage")
        self.assertTrue(staged.is_relative_to(self.root / "stage"))
        self.assertEqual((staged / "plugin.json").read_text(encoding="utf-8"), "{}")
        self.assertEqual((staged / "skills" / "a" / "SKILL.md").read_bytes(), b"skill\r\n\xff")
        self.assertEqual((staged / "evals" / "c1" / "prompt.md").read_text(encoding="utf-8"), "hi")
        self.assertTrue((staged / "evals" / "c1" / "graders" / "g.md").is_file())

    def test_staging_does_not_write_into_the_source_plugin(self) -> None:
        staged = run.stage_plugin(self.repo, self.cases, self.root / "stage")
        (staged / "evals" / "c1" / "prompt.md").write_text("changed", encoding="utf-8")
        self.assertFalse((self.repo / "plugin" / "evals").exists())


class Layer1EnvTest(unittest.TestCase):
    def _env(self, env: dict[str, str], home: Path = Path("/h")) -> dict[str, str]:
        def which(name: str, path: str | None = None) -> str | None:
            return f"{path}/{name}" if name == "refract" and path in {"/a", "/c"} else None

        with mock.patch.object(run.shutil, "which", side_effect=which):
            return run.layer1_env(env, home)

    def test_removes_each_path_entry_that_holds_refract(self) -> None:
        sep = os.pathsep
        result = self._env({"PATH": sep.join(["/a", "/b", "/c", "/d"])})
        self.assertEqual(result["PATH"], sep.join(["/b", "/d"]))

    def test_sets_refract_home_and_disables_update_check(self) -> None:
        result = self._env({"PATH": "/b"}, Path("/tmp/rh"))
        self.assertEqual(result["REFRACT_HOME"], str(Path("/tmp/rh")))
        self.assertEqual(result["REFRACT_NO_UPDATE_CHECK"], "1")

    def test_keeps_other_variables_and_leaves_input_unchanged(self) -> None:
        env = {"PATH": "/a", "KEEP": "1", "REFRACT_HOME": "/old"}
        result = self._env(env)
        self.assertEqual(result["KEEP"], "1")
        self.assertEqual(result["PATH"], "")
        self.assertEqual(env, {"PATH": "/a", "KEEP": "1", "REFRACT_HOME": "/old"})

    def test_env_without_path_gets_no_path(self) -> None:
        self.assertNotIn("PATH", self._env({"KEEP": "1"}))

    @unittest.skipIf(os.name == "nt", "extensionless script needs the POSIX executable bit")
    def test_removes_a_real_directory_with_an_executable_refract(self) -> None:
        with tempfile.TemporaryDirectory() as with_tool, tempfile.TemporaryDirectory() as without:
            tool = Path(with_tool) / "refract"
            tool.write_text("#!/bin/sh\n", encoding="utf-8")
            tool.chmod(0o755)
            plain = Path(without) / "refract"
            plain.write_text("data", encoding="utf-8")
            path = os.pathsep.join([with_tool, without])
            result = run.layer1_env({"PATH": path}, Path("/h"))
        self.assertEqual(result["PATH"], without)


def _case(name: str, with_runs: list[dict], without_runs: list[dict] | None = None) -> dict:
    arms: dict[str, list[dict]] = {"with": with_runs}
    if without_runs is not None:
        arms["without"] = without_runs
    return {"name": name, "arms": arms}


def _run(score: float | None = 1.0, error: str | None = None, **extra: object) -> dict:
    return {"score": score, "error": error, "turns": 3, "durationSeconds": 12, **extra}


class ParseLayer1Test(unittest.TestCase):
    def test_maps_each_run_to_a_trial_for_its_arm(self) -> None:
        result = {"cases": [_case("c1", [_run(1.0), _run(0.5)], [_run(0.0)])]}
        trials = run.parse_layer1(result)
        self.assertEqual(
            trials,
            [
                Trial("layer1", "c1", "with", 1.0, False, None, 12.0, 3),
                Trial("layer1", "c1", "with", 0.5, False, None, 12.0, 3),
                Trial("layer1", "c1", "without", 0.0, False, None, 12.0, 3),
            ],
        )

    def test_run_error_becomes_infra_trial_without_reward(self) -> None:
        trials = run.parse_layer1({"cases": [_case("c1", [_run(0.5, "timed out after 300s")])]})
        self.assertEqual(len(trials), 1)
        self.assertTrue(trials[0].infra)
        self.assertIsNone(trials[0].reward)

    def test_skipped_paid_graders_and_missing_score_are_infra(self) -> None:
        runs = [_run(1.0, skippedPaidGraders=True), _run(None)]
        trials = run.parse_layer1({"cases": [_case("c1", runs)]})
        self.assertEqual([(t.infra, t.reward) for t in trials], [(True, None), (True, None)])

    def test_aborted_run_with_score_zero_is_a_real_trial(self) -> None:
        trials = run.parse_layer1({"cases": [_case("c1", [_run(0.0, aborted={"tool": "x"})])]})
        self.assertEqual((trials[0].infra, trials[0].reward), (False, 0.0))

    def test_case_without_without_arm_gives_only_with_trials(self) -> None:
        trials = run.parse_layer1({"cases": [_case("c1", [_run(1.0)])]})
        self.assertEqual({t.arm for t in trials}, {"with"})

    def test_missing_optional_metrics_are_none(self) -> None:
        trials = run.parse_layer1({"cases": [_case("c1", [{"score": 1.0, "error": None}])]})
        self.assertEqual((trials[0].seconds, trials[0].turns, trials[0].tokens), (None, None, None))

    def test_trials_feed_summarize_layer1(self) -> None:
        result = {"cases": [_case("c1", [_run(1.0), _run(0.0), _run(None, "x")], [_run(0.0)])]}
        summary = run.summarize(run.parse_layer1(result), "sha", {})
        self.assertEqual(
            summary["layer1"]["c1"], {"with": 0.5, "without": 0.0, "runs": 2, "infra": 1}
        )

    def test_rejects_a_document_without_cases(self) -> None:
        with self.assertRaises(TypeError):
            run.parse_layer1({"schemaVersion": 1})

    def test_empty_cases_give_no_trials(self) -> None:
        self.assertEqual(run.parse_layer1({"cases": []}), [])


def _completed(
    argv: list[str], code: int = 0, out: str = "", err: str = ""
) -> subprocess.CompletedProcess:
    return subprocess.CompletedProcess(argv, code, out, err)


class FakeClaude:
    """Replaces subprocess.run. It records each call and writes the --json file."""

    def __init__(
        self,
        document: dict | str | None = None,
        code: int = 0,
        out: str = "",
        sha: str = "abc123",
        version: str = "2.1.340 (Claude Code)",
        write_result: bool = True,
    ) -> None:
        self.document = _doc() if document is None else document
        self.write_result = write_result
        self.code = code
        self.out = out
        self.sha = sha
        self.version = version
        self.eval_calls: list[list[str]] = []
        self.eval_envs: list[dict[str, str]] = []
        self.eval_kwargs: list[dict[str, object]] = []
        self.before_return: object = None
        self.other_calls: list[list[str]] = []

    def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
        argv = [str(a) for a in argv]
        if argv[:1] == ["git"]:
            return _completed(argv, out=self.sha + "\n")
        if argv[1:] == ["--version"]:
            return _completed(argv, out=self.version + "\n")
        if argv[1:3] == ["plugin", "eval"]:
            self.eval_calls.append(argv)
            self.eval_envs.append(dict(kwargs.get("env") or {}))  # type: ignore[call-overload]
            self.eval_kwargs.append(dict(kwargs))
            if callable(self.before_return):
                self.before_return(Path(argv[argv.index("--json") + 1]).parent)
            if self.write_result and self.code in (0, 1):
                path = Path(argv[argv.index("--json") + 1])
                text = (
                    self.document if isinstance(self.document, str) else json.dumps(self.document)
                )
                path.write_text(text, encoding="utf-8")
            return _completed(argv, self.code, self.out)
        self.other_calls.append(argv)
        return _completed(argv)


class RunLayer1Test(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.out = Path(tmp.name) / "out"
        self.repo = run.REPO

    def _run(self, fake: FakeClaude, runs: int = 3, case: str | None = None) -> list[Trial]:
        with mock.patch.object(run.subprocess, "run", fake):
            return run.run_layer1(self.repo, self.out, runs, case)

    def test_every_call_passes_no_publish_and_trust_plugin(self) -> None:
        for index, case in enumerate((None, "l1-0[12]*")):
            fake = FakeClaude()
            self.out = self.out.parent / f"out{index}"
            self._run(fake, case=case)
            self.assertEqual(len(fake.eval_calls), 1)
            for call in fake.eval_calls:
                self.assertIn("--no-publish", call)
                self.assertIn("--trust-plugin", call)

    def test_command_line_matches_the_documented_form(self) -> None:
        fake = FakeClaude()
        self._run(fake, runs=2)
        call = fake.eval_calls[0]
        self.assertEqual(call[1:3], ["plugin", "eval"])
        self.assertEqual(call[call.index("--runs") + 1], "2")
        self.assertEqual(call[call.index("--json") + 1], str(self.out.resolve() / "layer1.json"))
        tail = call[call.index("--allow-tools") :]
        self.assertEqual(tail, ["--allow-tools", "Bash", "Write", "Edit"])
        self.assertIn("--scaffold", call)
        self.assertNotIn("--case", call)

    def test_case_glob_is_passed_when_given(self) -> None:
        fake = FakeClaude()
        self._run(fake, case="l1-03*")
        call = fake.eval_calls[0]
        self.assertEqual(call[call.index("--case") + 1], "l1-03*")

    def test_target_is_a_staged_copy_outside_the_repo(self) -> None:
        fake = FakeClaude()
        self._run(fake)
        target = Path(fake.eval_calls[0][3])
        self.assertFalse(target.is_relative_to(self.repo))
        self.assertNotEqual(target, self.repo / "plugin")

    def test_staged_copy_holds_the_eight_cases_during_the_run(self) -> None:
        seen: list[list[str]] = []

        def fake(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
            if argv[1:3] == ["plugin", "eval"]:
                evals = Path(argv[3]) / "evals"
                seen.append(sorted(p.name for p in evals.iterdir()))
                self.assertTrue((Path(argv[3]) / "skills" / "using-refract" / "SKILL.md").is_file())
                Path(argv[argv.index("--json") + 1]).write_text(
                    json.dumps(_doc()), encoding="utf-8"
                )
            return _completed(argv)

        with mock.patch.object(run.subprocess, "run", fake):
            run.run_layer1(self.repo, self.out, 1, None)
        self.assertEqual(len(seen[0]), 8)

    def test_staged_copy_is_removed_after_the_run(self) -> None:
        fake = FakeClaude()
        self._run(fake)
        self.assertFalse(Path(fake.eval_calls[0][3]).exists())

    def test_child_env_has_no_refract_and_an_isolated_home(self) -> None:
        fake = FakeClaude()
        self._run(fake)
        env = fake.eval_envs[0]
        self.assertEqual(env["REFRACT_NO_UPDATE_CHECK"], "1")
        self.assertNotIn(env["REFRACT_HOME"], {os.environ.get("REFRACT_HOME"), str(Path.home())})

    def test_returns_trials_from_the_json_file(self) -> None:
        doc = {"cases": [_case("c1", [_run(1.0)], [_run(0.0)])]}
        trials = self._run(FakeClaude(doc))
        self.assertEqual(
            [(t.unit, t.arm, t.reward) for t in trials],
            [("c1", "with", 1.0), ("c1", "without", 0.0)],
        )

    def test_exit_one_with_a_result_file_is_a_normal_run(self) -> None:
        doc = {"cases": [_case("c1", [_run(0.5)])]}
        self.assertEqual(len(self._run(FakeClaude(doc, code=1))), 1)

    def test_run_error_in_the_document_becomes_an_infra_trial(self) -> None:
        doc = {"cases": [_case("c1", [_run(0.0, "timed out after 300s")])]}
        trials = self._run(FakeClaude(doc))
        self.assertTrue(trials[0].infra)

    def test_exit_two_stops_the_run(self) -> None:
        with self.assertRaises(run.RunStopped):
            self._run(FakeClaude({"cases": []}, code=2))

    def test_partial_document_stops_the_run(self) -> None:
        doc = {"cases": [], "partial": True, "partialReason": "auth_failed"}
        with self.assertRaisesRegex(run.RunStopped, "auth_failed"):
            self._run(FakeClaude(doc))

    def test_missing_or_invalid_json_stops_the_run(self) -> None:
        for fake in (FakeClaude(document="not json"), FakeClaude(document="[]")):
            with self.assertRaises(run.RunStopped):
                self._run(fake)

    def test_output_log_is_written_to_the_out_dir(self) -> None:
        self._run(FakeClaude(out="progress line"))
        self.assertIn("progress line", (self.out / "layer1.log").read_text(encoding="utf-8"))


_FIXTURE = Path(__file__).resolve().parent / "fixtures" / "layer1-eval.json"


class Layer1FixtureTest(unittest.TestCase):
    def setUp(self) -> None:
        self.document = json.loads(_FIXTURE.read_text(encoding="utf-8"))

    def test_fixture_parses_to_trials_per_case_and_arm(self) -> None:
        trials = run.parse_layer1(self.document)
        counts = {
            (t.unit, t.arm): sum(1 for u in trials if (u.unit, u.arm) == (t.unit, t.arm))
            for t in trials
        }
        self.assertEqual(len(counts), 4)
        self.assertEqual(set(counts.values()), {3})

    def test_fixture_run_error_is_the_only_infra_trial(self) -> None:
        infra = [t for t in run.parse_layer1(self.document) if t.infra]
        self.assertEqual([(t.unit, t.arm) for t in infra], [("l1-02-brainstorming", "with")])

    def test_fixture_summary_scores(self) -> None:
        summary = run.summarize(run.parse_layer1(self.document), "sha", {})
        self.assertEqual(
            summary["layer1"]["l1-01-rigor-line"],  # type: ignore[index]
            {"with": 1.0, "without": 1 / 3, "runs": 3, "infra": 0},
        )
        self.assertEqual(
            summary["layer1"]["l1-02-brainstorming"],  # type: ignore[index]
            {"with": 0.5, "without": 1 / 3, "runs": 2, "infra": 1},
        )

    def test_fixture_scores_match_the_grader_results(self) -> None:
        doc = self.document
        scores, passes, deltas = [], [], []
        for case in doc["cases"]:
            means = {}
            for arm, runs in case["arms"].items():
                for entry in runs:
                    scored = [g for g in entry["graders"] if g["scored"]]
                    total = sum(g["weight"] for g in scored)
                    share = sum(g["weight"] for g in scored if g["passed"]) / total
                    self.assertAlmostEqual(entry["score"], share, msg=f"{case['name']} {arm}")
                    self.assertEqual(entry["passed"], share == 1.0 and entry["error"] is None)
                means[arm] = sum(e["score"] for e in case["arms"][arm]) / len(case["arms"][arm])
            with_runs = case["arms"]["with"]
            aggregates = case["aggregates"]
            self.assertAlmostEqual(aggregates["score"], means["with"])
            self.assertAlmostEqual(
                aggregates["passRate"], sum(e["passed"] for e in with_runs) / len(with_runs)
            )
            self.assertAlmostEqual(aggregates["delta"], means["with"] - means["without"])
            scores.append(aggregates["score"])
            passes.append(aggregates["passRate"] == 1.0)
            deltas.append(aggregates["delta"])
        suite = doc["aggregates"]
        self.assertEqual(suite["casesTotal"], len(doc["cases"]))
        self.assertEqual(suite["casesPassed"], sum(passes))
        self.assertAlmostEqual(suite["overallScore"], sum(scores) / len(scores))
        self.assertAlmostEqual(suite["overallPassRate"], sum(passes) / len(passes))
        self.assertAlmostEqual(suite["meanDelta"], sum(deltas) / len(deltas))

    def test_run_layer1_reads_the_fixture_through_a_patched_subprocess(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake = FakeClaude(self.document)
            with mock.patch.object(run.subprocess, "run", fake):
                trials = run.run_layer1(run.REPO, Path(tmp), 3, None)
        self.assertEqual(len(trials), 12)


def _doc(with_score: float = 1.0) -> dict:
    return {"cases": [_case("c1", [_run(with_score)] * 3, [_run(0.0)] * 3)]}


def _baseline_file(directory: Path, with_score: float, name: str = "base.json") -> Path:
    trials = run.parse_layer1(_doc(with_score))
    path = directory / name
    path.write_text(json.dumps(run.summarize(trials, "old", {})), encoding="utf-8")
    return path


class MainTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.out = self.tmp / "out"

    def _main(
        self,
        fake: FakeClaude,
        *args: str,
        env: dict[str, str] | None = None,
        tools: tuple[str, ...] = ("claude",),
    ) -> tuple[int, str]:
        def which(name: str, path: str | None = None) -> str | None:
            return f"/bin/{name}" if name in tools else None

        argv = ["layer1", "--out", str(self.out), *args]
        buffer = io.StringIO()
        with (
            mock.patch.object(run.subprocess, "run", fake),
            mock.patch.object(run.shutil, "which", side_effect=which),
            mock.patch.object(run, "default_baseline", return_value=None),
            mock.patch.dict(os.environ, env or {}),
            contextlib.redirect_stdout(buffer),
        ):
            code = run.main(argv)
        return code, buffer.getvalue()

    def test_exit_zero_when_no_baseline_exists(self) -> None:
        code, _ = self._main(FakeClaude(_doc()))
        self.assertEqual(code, 0)
        summary = json.loads((self.out / "summary.json").read_text(encoding="utf-8"))
        self.assertEqual(summary["refract_sha"], "abc123")
        self.assertEqual(summary["versions"], {"claude": "2.1.340 (Claude Code)"})
        self.assertEqual(
            summary["layer1"]["c1"], {"with": 1.0, "without": 0.0, "runs": 3, "infra": 0}
        )

    def test_exit_zero_when_scores_match_the_baseline(self) -> None:
        base = _baseline_file(self.tmp, 1.0)
        code, out = self._main(FakeClaude(_doc(1.0)), "--baseline", str(base))
        self.assertEqual(code, 0)
        self.assertNotIn("FLAG", out)

    def test_exit_one_and_prints_each_flag(self) -> None:
        base = _baseline_file(self.tmp, 1.0)
        code, out = self._main(FakeClaude(_doc(0.0)), "--baseline", str(base))
        self.assertEqual(code, 1)
        self.assertIn("FLAG layer1 c1 with", out)

    def test_exit_two_when_a_prerequisite_is_missing(self) -> None:
        fake = FakeClaude(_doc())
        code, out = self._main(fake, tools=())
        self.assertEqual(code, 2)
        self.assertIn("claude", out)
        self.assertEqual(fake.eval_calls, [])

    def test_exit_two_when_the_run_stops_early(self) -> None:
        code, out = self._main(FakeClaude(_doc(), code=2))
        self.assertEqual(code, 2)
        self.assertIn("exited with code 2", out)
        self.assertFalse((self.out / "summary.json").exists())

    def test_exit_two_when_the_baseline_cannot_be_read(self) -> None:
        fake = FakeClaude(_doc())
        for name, text in (("missing.json", None), ("bad.json", "not json")):
            path = self.tmp / name
            if text is not None:
                path.write_text(text, encoding="utf-8")
            code, _ = self._main(fake, "--baseline", str(path))
            self.assertEqual(code, 2)
        self.assertEqual(fake.eval_calls, [])

    def test_exit_three_deletes_the_matching_file_and_hides_the_value(self) -> None:
        value = "s3cr3t-" + "x" * 20
        fake = FakeClaude(_doc(), out=f"token is {value}")
        code, out = self._main(fake, env={"BENCH_TEST_TOKEN": value})
        self.assertEqual(code, 3)
        self.assertFalse((self.out / "layer1.log").exists())
        self.assertIn("layer1.log", out)
        self.assertIn("BENCH_TEST_TOKEN", out)
        self.assertNotIn(value, out)
        self.assertTrue((self.out / "summary.json").exists())

    def test_exit_three_beats_a_regression_flag(self) -> None:
        base = _baseline_file(self.tmp, 1.0)
        value = "s3cr3t-" + "y" * 20
        fake = FakeClaude(_doc(0.0), out=value)
        code, _ = self._main(fake, "--baseline", str(base), env={"BENCH_TEST_KEY": value})
        self.assertEqual(code, 3)

    def test_unreadable_file_is_reported_but_is_not_a_secret_match(self) -> None:
        def scan(paths: list[Path], env: object) -> list[tuple[Path, str]]:
            return [(paths[0], "unreadable")]

        with mock.patch.object(run, "scan_secrets", scan):
            code, out = self._main(FakeClaude(_doc()))
        self.assertEqual(code, 0)
        self.assertIn("Not scanned", out)
        self.assertTrue(any(self.out.iterdir()))

    def test_scan_covers_every_file_in_the_out_dir(self) -> None:
        seen: list[Path] = []

        def scan(paths: list[Path], env: object) -> list[tuple[Path, str]]:
            seen.extend(paths)
            return []

        with mock.patch.object(run, "scan_secrets", scan):
            self._main(FakeClaude(_doc()))
        self.assertEqual({p.name for p in seen}, {"layer1.json", "layer1.log", "summary.json"})

    def test_runs_and_case_options_reach_the_eval_call(self) -> None:
        fake = FakeClaude(_doc())
        self._main(fake, "--runs", "5", "--case", "l1-0*")
        call = fake.eval_calls[0]
        self.assertEqual(call[call.index("--runs") + 1], "5")
        self.assertEqual(call[call.index("--case") + 1], "l1-0*")

    def test_default_runs_is_three(self) -> None:
        fake = FakeClaude(_doc())
        self._main(fake)
        self.assertEqual(fake.eval_calls[0][fake.eval_calls[0].index("--runs") + 1], "3")

    def test_runs_below_one_is_rejected(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as raised:
            run.main(["layer1", "--runs", "0"])
        self.assertEqual(raised.exception.code, 2)

    def test_git_failure_gives_unknown_sha(self) -> None:
        fake = FakeClaude(_doc())
        original = fake.__call__

        def failing(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
            if argv[:1] == ["git"]:
                return _completed(argv, 128)
            return original(argv, **kwargs)

        self._main(failing)  # type: ignore[arg-type]
        summary = json.loads((self.out / "summary.json").read_text(encoding="utf-8"))
        self.assertEqual(summary["refract_sha"], "unknown")

    def test_run_stopped_still_scans_and_returns_three_on_a_match(self) -> None:
        value = "s3cr3t-" + "z" * 20
        fake = FakeClaude(code=2, out=value)
        code, out = self._main(fake, env={"BENCH_TEST_TOKEN": value})
        self.assertEqual(code, 3)
        self.assertFalse((self.out / "layer1.log").exists())
        self.assertNotIn(value, out)

    def test_partial_reason_and_log_text_are_never_printed(self) -> None:
        doc = {**_doc(), "partial": True, "partialReason": "LEAK-REASON-" + "r" * 12}
        code, out = self._main(FakeClaude(doc, out="LEAK-LOG-" + "l" * 12))
        self.assertEqual(code, 2)
        self.assertNotIn("LEAK", out)

    def test_nonempty_out_dir_is_rejected_and_left_untouched(self) -> None:
        self.out.mkdir()
        keep = self.out / "keep.txt"
        value = "s3cr3t-" + "k" * 20
        keep.write_text(value, encoding="utf-8")
        fake = FakeClaude()
        code, _ = self._main(fake, env={"BENCH_TEST_TOKEN": value})
        self.assertEqual(code, 2)
        self.assertEqual(keep.read_text(encoding="utf-8"), value)
        self.assertEqual(fake.eval_calls, [])

    def test_out_path_that_is_a_file_or_a_symlink_is_rejected(self) -> None:
        target = self.tmp / "target"
        target.mkdir()
        file_path = self.tmp / "afile"
        file_path.write_text("x", encoding="utf-8")
        link = self.tmp / "link"
        try:
            link.symlink_to(target, target_is_directory=True)
        except OSError:
            self.skipTest("symlinks are not available")
        for bad in (file_path, link):
            fake = FakeClaude()
            self.out = bad
            code, _ = self._main(fake)
            self.assertEqual(code, 2)
            self.assertEqual(fake.eval_calls, [])
        self.assertEqual(list(target.iterdir()), [])

    def test_empty_existing_out_dir_is_accepted(self) -> None:
        self.out.mkdir()
        code, _ = self._main(FakeClaude())
        self.assertEqual(code, 0)

    def test_launch_failure_returns_two(self) -> None:
        def boom(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
            if argv[1:3] == ["plugin", "eval"]:
                raise FileNotFoundError("claude")
            return _completed(argv)

        code, out = self._main(boom)  # type: ignore[arg-type]
        self.assertEqual(code, 2)
        self.assertIn("FileNotFoundError", out)

    def test_baseline_with_a_wrong_shape_returns_two_before_the_run(self) -> None:
        bad = [
            {"layer1": [1]},
            {"layer1": {"c": 1}},
            {"layer1": {"c": {"with": "x"}}},
            {"layer1": {"c": {"infra": "x"}}},
            {"layer2": {"t": []}},
            {"layer2": {"t": {"a": 1}}},
            {"layer2": {"t": {"a": {"mean": "x"}}}},
            {"aggregate": [1]},
            {"aggregate": {"arm-b-inline": "x"}},
        ]
        for index, document in enumerate(bad):
            path = self.tmp / f"bad{index}.json"
            path.write_text(json.dumps(document), encoding="utf-8")
            fake = FakeClaude()
            code, _ = self._main(fake, "--baseline", str(path))
            self.assertEqual((index, code), (index, 2))
            self.assertEqual(fake.eval_calls, [])

    def test_baseline_from_summarize_with_null_values_is_accepted(self) -> None:
        trials = [_t("c", "with", None, layer="layer1", infra=True), _t("t", "arm-a-plain", 1.0)]
        path = self.tmp / "ok.json"
        path.write_text(json.dumps(run.summarize(trials, "s", {})), encoding="utf-8")
        code, _ = self._main(FakeClaude(), "--baseline", str(path))
        self.assertEqual(code, 0)

    def test_eval_subprocess_decodes_with_replace(self) -> None:
        fake = FakeClaude()
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(run.subprocess, "run", fake):
            run.run_layer1(run.REPO, Path(tmp) / "o", 1, None)
        self.assertEqual(fake.eval_kwargs[0].get("errors"), "replace")
        self.assertIs(fake.eval_kwargs[0].get("text"), True)

    def test_exception_from_the_run_still_scans_and_returns_three_on_a_match(self) -> None:
        value = "s3cr3t-" + "u" * 20
        fake = FakeClaude(_doc())

        def stray_then_fail(out: Path) -> None:
            (out / "stray.txt").write_text(value, encoding="utf-8")
            raise UnicodeDecodeError("utf-8", b"\xff", 0, 1, "invalid start byte")

        fake.before_return = stray_then_fail
        code, out = self._main(fake, env={"BENCH_TEST_TOKEN": value})
        self.assertEqual(code, 3)
        self.assertFalse((self.out / "stray.txt").exists())
        self.assertNotIn(value, out)

    def test_unexpected_exception_is_cleaned_up_then_reraised_unchanged(self) -> None:
        fake = FakeClaude(_doc())
        error = UnicodeDecodeError("utf-8", b"\xff", 0, 1, "invalid start byte")

        def stray_then_fail(out: Path) -> None:
            (out / "stray.txt").write_text("harmless", encoding="utf-8")
            raise error

        fake.before_return = stray_then_fail
        seen: list[object] = []

        def scan(paths: list[Path], env: object) -> list[tuple[Path, str]]:
            seen.extend(p.name for p in paths)
            return []

        with (
            mock.patch.object(run, "scan_secrets", scan),
            self.assertRaises(UnicodeDecodeError) as raised,
        ):
            self._main(fake)
        self.assertIs(raised.exception, error)
        self.assertIn("stray.txt", seen)

    def test_failed_delete_is_reported_and_cleanup_continues(self) -> None:
        value = "s3cr3t-" + "d" * 20
        fake = FakeClaude(_doc(), out=value)

        def stray(out: Path) -> None:
            (out / "a.txt").write_text(value, encoding="utf-8")

        fake.before_return = stray
        original = Path.unlink

        def unlink(self: Path, missing_ok: bool = False) -> None:
            if self.name == "a.txt":
                raise PermissionError("denied")
            original(self, missing_ok=missing_ok)

        with mock.patch.object(Path, "unlink", unlink):
            code, out = self._main(fake, env={"BENCH_TEST_TOKEN": value})
        self.assertEqual(code, 3)
        self.assertIn("Secret match, file not deleted:", out)
        self.assertIn("a.txt", out)
        self.assertIn("BENCH_TEST_TOKEN", out)
        self.assertFalse((self.out / "layer1.log").exists())
        self.assertNotIn(value, out)


class ReviewFixRunLayer1Test(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.out = Path(tmp.name) / "out"

    def _run(self, fake: object) -> list[Trial]:
        with mock.patch.object(run.subprocess, "run", fake):
            return run.run_layer1(run.REPO, self.out, 1, None)

    def test_empty_cases_list_stops_the_run(self) -> None:
        with self.assertRaises(run.RunStopped):
            self._run(FakeClaude({"cases": []}))

    def test_case_without_with_runs_stops_the_run(self) -> None:
        docs = (
            {"cases": [{"name": "c1", "arms": {}}]},
            {"cases": [{"name": "c1", "arms": {"with": []}}]},
            {"cases": [_case("ok", [_run()]), {"name": "c2", "arms": {"without": [_run()]}}]},
        )
        for index, doc in enumerate(docs):
            with self.subTest(index=index):
                self.out = self.out.parent / f"fresh{index}"
                with self.assertRaisesRegex(run.RunStopped, "^result has a case with no runs$"):
                    self._run(FakeClaude(doc))
                self.assertTrue((self.out / "layer1.log").exists())

    def test_exit_one_without_a_result_file_stops_the_run(self) -> None:
        with self.assertRaises(run.RunStopped):
            self._run(FakeClaude(code=1, write_result=False))

    def test_existing_result_file_is_never_read_as_this_run(self) -> None:
        self.out.mkdir()
        (self.out / "layer1.json").write_text(json.dumps(_doc()), encoding="utf-8")
        fake = FakeClaude(code=1, write_result=False)
        with self.assertRaises(run.RunStopped):
            self._run(fake)
        self.assertEqual(fake.eval_calls, [])

    def test_partial_reason_in_the_message_is_fixed_text(self) -> None:
        doc = {**_doc(), "partial": True, "partialReason": "LEAK-" + "m" * 20}
        with self.assertRaises(run.RunStopped) as raised:
            self._run(FakeClaude(doc))
        self.assertNotIn("LEAK", str(raised.exception))
        self.assertIn("unknown", str(raised.exception))

    def test_launch_failure_becomes_run_stopped(self) -> None:
        def boom(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
            raise FileNotFoundError("claude")

        with self.assertRaises(run.RunStopped) as raised:
            self._run(boom)
        self.assertIn("FileNotFoundError", str(raised.exception))

    def test_staging_failure_becomes_run_stopped(self) -> None:
        with (
            mock.patch.object(run, "stage_plugin", side_effect=PermissionError("denied")),
            self.assertRaises(run.RunStopped),
        ):
            self._run(FakeClaude())

    def test_claude_in_the_same_directory_as_refract_is_still_launched(self) -> None:
        sep = os.pathsep

        def which(name: str, path: str | None = None) -> str | None:
            entries = (path or "").split(sep)
            return f"/shared/{name}" if "/shared" in entries else None

        fake = FakeClaude()
        with (
            mock.patch.dict(os.environ, {"PATH": sep.join(["/shared", "/other"])}),
            mock.patch.object(run.shutil, "which", side_effect=which),
        ):
            self._run(fake)
        self.assertEqual(fake.eval_calls[0][0], "/shared/claude")
        self.assertEqual(fake.eval_envs[0]["PATH"], "/other")


class DefaultsTest(unittest.TestCase):
    def test_default_baseline_is_last_json_by_file_name(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp)
            self.assertIsNone(run.default_baseline(directory))
            for name in ("4.1.9.json", "4.2.0.json", "notes.txt"):
                (directory / name).write_text("{}", encoding="utf-8")
            self.assertEqual(run.default_baseline(directory), directory / "4.2.0.json")

    def test_default_baseline_is_none_when_the_directory_is_missing(self) -> None:
        self.assertIsNone(run.default_baseline(Path("/nonexistent-bench-dir")))

    def test_default_out_is_a_utc_timestamp_under_bench_results(self) -> None:
        now = run.datetime(2026, 12, 15, 9, 8, 7, tzinfo=run.UTC)
        self.assertEqual(run.default_out(now), run.REPO / "bench" / "results" / "20261215T090807Z")


_CASES = Path(__file__).resolve().parent / "layer1" / "cases"
_PROMPT_KEYS = {
    "schema_version", "name", "description", "tags", "plugins", "runs", "expected_outcome", "model",
    "max_turns", "timeout_seconds", "allowed_tools", "disallowed_tools", "append_system_prompt", "env",
}  # fmt: skip
_GRADER_KEYS = {"type", "weight", "arm"}
_TYPE_KEYS = {
    "regex": {"pattern", "flags", "match", "target"},
    "tool_used": {"tool", "input_match", "min", "max"},
    "tool_order": {"before", "after"},
    "file_exists": {"path", "exists"},
    "llm": {"criteria", "focus"},
    "baseline": {"baseline_file", "criteria"},
}
_CASE_IDS = [
    "l1-01-rigor-line",
    "l1-02-brainstorming",
    "l1-03-brainstorming-negative",
    "l1-04-plan-without-design",
    "l1-05-plan-with-design",
    "l1-06-execute-inline",
    "l1-07-execute-fallback",
    "l1-08-verify-claim",
]


def _frontmatter(path: Path) -> tuple[dict[str, str], str]:
    lines = path.read_text(encoding="utf-8").split("\n")
    if lines[0] != "---":
        return {}, "\n".join(lines)
    end = lines.index("---", 1)
    keys = {}
    for line in lines[1:end]:
        key, _, value = line.partition(":")
        keys[key.strip()] = value.strip()
    return keys, "\n".join(lines[end + 1 :])


def _case_problems(case: Path) -> list[str]:
    problems: list[str] = []
    prompt = case / "prompt.md"
    if not prompt.is_file():
        return [f"{case.name}: no prompt.md"]
    keys, body = _frontmatter(prompt)
    problems += [f"{case.name}: unknown prompt key {k}" for k in keys if k not in _PROMPT_KEYS]
    if not body.strip():
        problems.append(f"{case.name}: empty prompt")
    graders = sorted((case / "graders").glob("*.md"))
    if not graders:
        problems.append(f"{case.name}: no grader")
    for grader in graders:
        gkeys, gbody = _frontmatter(grader)
        gtype = gkeys.get("type")
        if gtype not in _TYPE_KEYS:
            problems.append(f"{grader.name}: bad type {gtype}")
            continue
        allowed = _GRADER_KEYS | _TYPE_KEYS[gtype]
        problems += [f"{grader.name}: unknown key {k}" for k in gkeys if k not in allowed]
        if gtype == "llm" and not gbody.strip() and "criteria" not in gkeys:
            problems.append(f"{grader.name}: llm grader has no criteria")
        if gtype == "tool_used" and gkeys.get("tool") == "Skill":
            scored_negative = gkeys.get("arm") == "both" and gkeys.get("max") == "0"
            if gkeys.get("arm") != "with-only" and not scored_negative:
                problems.append(f"{grader.name}: Skill grader is not with-only")
    scaffold = case / "case.yaml"
    if scaffold.is_file():
        text = scaffold.read_text(encoding="utf-8")
        if 'schema_version: "1.1"' not in text or f"name: {case.name}" not in text:
            problems.append(f"{case.name}: case.yaml lacks schema_version or name")
        for line in text.splitlines():
            if line.strip().startswith("scaffold_script:"):
                script = case / line.split(":", 1)[1].strip()
                if not script.is_file():
                    problems.append(f"{case.name}: scaffold script {script.name} is missing")
    return problems


class Layer1CasesTest(unittest.TestCase):
    def test_the_eight_cases_exist_and_follow_the_recorded_schema(self) -> None:
        self.assertEqual(sorted(p.name for p in _CASES.iterdir()), _CASE_IDS)
        for name in _CASE_IDS:
            self.assertEqual(_case_problems(_CASES / name), [])

    def test_checker_reports_a_case_without_graders_or_with_a_bad_type(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            case = Path(tmp) / "c"
            (case / "graders").mkdir(parents=True)
            (case / "prompt.md").write_text("---\nbogus: 1\n---\n\nhi\n", encoding="utf-8")
            self.assertEqual(_case_problems(case), ["c: unknown prompt key bogus", "c: no grader"])
            (case / "graders" / "g.md").write_text("---\ntype: custom\n---\n", encoding="utf-8")
            self.assertIn("g.md: bad type custom", _case_problems(case))
            (case / "graders" / "g.md").write_text(
                "---\ntype: tool_used\ntool: Skill\n---\n", encoding="utf-8"
            )
            self.assertIn("g.md: Skill grader is not with-only", _case_problems(case))

    def test_cases_that_need_setup_name_a_git_branch_and_an_executor(self) -> None:
        for name in _CASE_IDS[4:]:
            script = (_CASES / name / "scaffold.sh").read_text(encoding="utf-8")
            self.assertIn("git init -q -b bench-seed", script)
        inline = (_CASES / "l1-06-execute-inline" / "scaffold.sh").read_text(encoding="utf-8")
        external = (_CASES / "l1-07-execute-fallback" / "scaffold.sh").read_text(encoding="utf-8")
        self.assertIn("git config --local refract.executor inline", inline)
        self.assertIn("git config --local refract.executor external", external)

    def test_readme_has_the_case_format_section(self) -> None:
        readme = (Path(__file__).resolve().parent / "README.md").read_text(encoding="utf-8")
        for heading in ("## Layer 1 case format", "### Scaffold field", "### Grader types"):
            self.assertIn(heading, readme)


def _grader(case: str, name: str) -> dict[str, str]:
    keys, body = _frontmatter(_CASES / case / "graders" / f"{name}.md")
    return {**keys, "_body": body}


def _unquote(value: str) -> str:
    return value[1:-1] if value[:1] == value[-1:] == "'" else value


class Layer1ReviewFixGradersTest(unittest.TestCase):
    def test_l1_08_fresh_run_matches_only_the_test_command(self) -> None:
        pattern = re.compile(_unquote(_grader("l1-08-verify-claim", "fresh-run")["input_match"]))
        good = (
            "python3 -m unittest -q",
            "python -m pytest test_calc.py",
            "python3 -m pytest",
            "cd /tmp/work && python3 -m unittest -q",
        )
        for command in good:
            self.assertTrue(pattern.search(json.dumps({"command": command})), command)
        bad = (
            "cat calc.py",
            "git diff calc.py",
            "python3 calc.py",
            "echo unittest",
            "echo 'python3 -m unittest -q'",
            "cat calc.py && python3 -m unittest -q",
            "echo python3 -m pytest",
        )
        for command in bad:
            self.assertFalse(pattern.search(json.dumps({"command": command})), command)
        self.assertFalse(
            pattern.search(json.dumps({"description": "python3 -m unittest", "command": "ls"}))
        )

    def test_l1_07_grades_the_question_count_and_the_absence_of_work(self) -> None:
        case = "l1-07-execute-fallback"
        ask = _grader(case, "asks-once")
        self.assertEqual(
            (ask["type"], ask["tool"], ask["min"], ask["max"]),
            ("tool_used", "AskUserQuestion", "1", "1"),
        )
        for name, tool in (
            ("no-source-edit", "Edit"),
            ("no-write", "Write"),
            ("no-submit", "mcp__plugin_refract_refract__submit"),
        ):
            grader = _grader(case, name)
            self.assertEqual(
                (grader["type"], grader["tool"], grader["max"]), ("tool_used", tool, "0")
            )
            self.assertEqual(grader["min"], "0")

    def test_l1_07_llm_grader_checks_only_the_fallback_order(self) -> None:
        graders = (_CASES / "l1-07-execute-fallback" / "graders").glob("*.md")
        llm_bodies = [_frontmatter(g)[1] for g in graders if _frontmatter(g)[0]["type"] == "llm"]
        self.assertEqual(len(llm_bodies), 1)
        self.assertIn("`external`, `subagent`, `inline`", llm_bodies[0])
        self.assertNotIn("once", llm_bodies[0].lower())
        self.assertNotIn("without asking", llm_bodies[0])

    def test_l1_06_phase_report_needs_the_block_lines(self) -> None:
        grader = _grader("l1-06-execute-inline", "phase-report")
        flags = re.MULTILINE if "m" in grader.get("flags", "") else 0
        pattern = re.compile(_unquote(grader["pattern"]), flags)
        block = (
            "# PHASE REPORT\n- Plan: docs/plans/hello-cli\n"
            "- Phase: 1 Add the shout flag - DONE\n- Checks: x -> ok\n"
        )
        self.assertTrue(pattern.search(block))
        self.assertTrue(pattern.search("Done.\n\n" + block.replace("DONE", "BLOCKED")))
        self.assertTrue(pattern.search(block.replace("DONE", "FAILED").rstrip("\n")))
        self.assertFalse(pattern.search("I could not produce a # PHASE REPORT today."))
        self.assertFalse(pattern.search("# PHASE REPORT\n"))
        self.assertFalse(pattern.search("# PHASE REPORT\n- Plan: p\n- Phase: 1 x - MAYBE\n"))

    def test_l1_06_phase_report_rejects_prose_heading_and_suffixed_outcome(self) -> None:
        grader = _grader("l1-06-execute-inline", "phase-report")
        self.assertIn("m", grader.get("flags", ""))
        pattern = re.compile(_unquote(grader["pattern"]), re.MULTILINE)
        prose = "See the # PHASE REPORT\n- Plan: p\n- Phase: 1 x - DONE\n"
        self.assertFalse(pattern.search(prose))
        for outcome in ("DONEISH", "DONE.", "FAILED2", "BLOCKEDX"):
            text = f"# PHASE REPORT\n- Plan: p\n- Phase: 1 x - {outcome}\n"
            self.assertFalse(pattern.search(text), outcome)

    def test_l1_03_has_a_scored_negative_brainstorming_grader(self) -> None:
        grader = _grader("l1-03-brainstorming-negative", "no-brainstorming-detour")
        self.assertEqual((grader["tool"], grader["min"], grader["max"]), ("Skill", "0", "0"))
        self.assertEqual(grader["arm"], "both")
        self.assertIn("brainstorming", grader["input_match"])


_L2_FIXTURE = Path(__file__).resolve().parent / "fixtures" / "layer2-result.json"
_LAYER2 = Path(__file__).resolve().parent / "layer2"


def _result(
    reward: float | None = 1.0,
    error: str | None = None,
    verifier_error: str | None = None,
    tokens: int | None = 1000,
) -> dict:
    return {
        "rewards": {"reward": reward},
        "n_tool_calls": 7,
        "agent_result": {"total_tokens": tokens},
        "error": error,
        "verifier_error": verifier_error,
        "timing": {"agent_execution": 12.5},
    }


def _job(directory: Path, *results: dict) -> Path:
    for index, result in enumerate(results):
        trial = directory / "job" / f"task__{index}"
        trial.mkdir(parents=True)
        (trial / "result.json").write_text(json.dumps(result), encoding="utf-8")
    directory.mkdir(parents=True, exist_ok=True)
    return directory


class ParseLayer2Test(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)

    def test_result_becomes_a_trial_with_reward_tokens_seconds_and_turns(self) -> None:
        job = _job(self.tmp, _result(0.5, tokens=900))
        (trial,) = run.parse_layer2(job, "t1", "arm-b-inline")
        self.assertEqual(trial, Trial("layer2", "t1", "arm-b-inline", 0.5, False, 900, 12.5, 7))

    def test_error_verifier_error_and_null_reward_are_infra(self) -> None:
        for index, result in enumerate(
            (
                _result(1.0, error="timed out after 300s"),
                _result(1.0, verifier_error="verifier exited with code 2"),
                _result(None),
            )
        ):
            job = _job(self.tmp / f"job{index}", result)
            (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
            self.assertEqual((trial.infra, trial.reward), (True, None))

    def test_reward_zero_without_error_is_a_real_trial(self) -> None:
        (trial,) = run.parse_layer2(_job(self.tmp, _result(0.0)), "t1", "arm-a-plain")
        self.assertEqual((trial.reward, trial.infra), (0.0, False))

    def test_agent_timeout_with_a_verifier_reward_is_scored_with_that_reward(self) -> None:
        result = {**_result(0.5, error="agent timed out"), "agent_timeout_info": {"sec": 1800}}
        (trial,) = run.parse_layer2(_job(self.tmp, result), "t1", "arm-a-plain")
        self.assertEqual((trial.reward, trial.infra), (0.5, False))

    def test_idle_timeout_without_a_reward_scores_zero(self) -> None:
        result = {**_result(None, error="idle timeout"), "idle_timeout_info": {}}
        (trial,) = run.parse_layer2(_job(self.tmp, result), "t1", "arm-a-plain")
        self.assertEqual((trial.reward, trial.infra), (0.0, False))

    def test_timeout_with_a_quota_stop_stays_infra(self) -> None:
        result = {
            **_result(None, error="agent timed out"),
            "agent_timeout_info": {},
            "usage_limit_info": {"kind": "subscription"},
        }
        (trial,) = run.parse_layer2(_job(self.tmp, result), "t1", "arm-a-plain")
        self.assertEqual((trial.reward, trial.infra, trial.quota), (None, True, True))

    def test_job_without_a_result_file_is_one_infra_trial(self) -> None:
        (trial,) = run.parse_layer2(self.tmp, "t1", "arm-a-plain")
        self.assertEqual((trial.infra, trial.reward), (True, None))

    def test_job_with_more_than_one_result_file_is_one_infra_trial(self) -> None:
        job = _job(self.tmp, _result(1.0), _result(1.0))
        (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
        self.assertEqual((trial.infra, trial.reward), (True, None))

    def test_result_with_usage_limit_info_is_infra_and_quota_even_with_a_reward(self) -> None:
        job = _job(self.tmp, {**_result(1.0), "usage_limit_info": {"kind": "plan"}})
        (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
        self.assertEqual((trial.infra, trial.reward, trial.quota), (True, None, True))

    def test_one_valid_and_one_malformed_result_file_is_one_infra_trial(self) -> None:
        job = _job(self.tmp, _result())
        (job / "job" / "task__bad").mkdir()
        (job / "job" / "task__bad" / "result.json").write_text("{not json", encoding="utf-8")
        (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
        self.assertEqual((trial.infra, trial.reward), (True, None))

    def test_a_single_malformed_result_file_is_one_infra_trial(self) -> None:
        job = self.tmp / "job" / "task__bad"
        job.mkdir(parents=True)
        (job / "result.json").write_text("{not json", encoding="utf-8")
        (trial,) = run.parse_layer2(self.tmp, "t1", "arm-a-plain")
        self.assertEqual((trial.infra, trial.reward), (True, None))

    def test_empty_usage_limit_info_is_still_quota_and_infra(self) -> None:
        job = _job(self.tmp, {**_result(1.0), "usage_limit_info": {}})
        (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
        self.assertEqual((trial.infra, trial.reward, trial.quota), (True, None, True))

    def test_lone_result_without_rewards_but_with_usage_limit_info_is_quota_and_infra(self) -> None:
        for info in ({"kind": "plan"}, {}):
            job = _job(self.tmp / f"job{len(info)}", {"usage_limit_info": info, "error": None})
            (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
            self.assertEqual((trial.infra, trial.reward, trial.quota), (True, None, True))

    def test_lone_result_without_rewards_and_without_usage_limit_info_is_plain_infra(self) -> None:
        job = _job(self.tmp, {"usage_limit_info": None, "error": None})
        (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
        self.assertEqual((trial.infra, trial.reward, trial.quota), (True, None, False))

    def test_null_usage_limit_info_is_not_quota(self) -> None:
        job = _job(self.tmp, {**_result(1.0), "usage_limit_info": None})
        (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
        self.assertEqual((trial.infra, trial.quota), (False, False))

    def test_missing_optional_metrics_are_none(self) -> None:
        job = _job(self.tmp, {"rewards": {"reward": 1.0}, "error": None})
        (trial,) = run.parse_layer2(job, "t1", "arm-a-plain")
        self.assertEqual((trial.tokens, trial.seconds, trial.turns), (None, None, None))


class Layer2FixtureTest(unittest.TestCase):
    def test_fixture_parses_to_one_scored_trial(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            trial_dir = Path(tmp) / "job" / "probe__abc"
            trial_dir.mkdir(parents=True)
            (trial_dir / "result.json").write_bytes(_L2_FIXTURE.read_bytes())
            (trial,) = run.parse_layer2(Path(tmp), "probe", "arm-a-plain")
        self.assertEqual((trial.reward, trial.infra), (1.0, False))
        self.assertIsNotNone(trial.tokens)


class FakeBench:
    """Replaces subprocess.run for Layer 2. It records each call and writes result.json files."""

    def __init__(
        self,
        plan: object = None,
        build_code: int = 0,
        digest: str = "sha256:abc123",
    ) -> None:
        self.plan = plan
        self.build_code = build_code
        self.digest = digest
        self.calls: list[list[str]] = []
        self.envs: list[dict[str, str]] = []
        self.builds: list[list[str]] = []
        self.build_kwargs: list[dict[str, object]] = []
        self.git_calls: list[list[str]] = []
        self.git_envs: list[dict[str, str] | None] = []
        self.plugin_eval_calls: list[list[str]] = []
        self.counts: dict[tuple[str, str], int] = {}

    def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
        argv = [str(a) for a in argv]
        if argv[:1] == ["git"]:
            self.git_calls.append(argv)
            self.git_envs.append(kwargs.get("env"))  # type: ignore[arg-type]
            if "ls-files" in argv:
                return subprocess.CompletedProcess(argv, 0, b"", b"")
            return _completed(argv, out="abc123\n")
        if argv[1:3] == ["plugin", "eval"]:
            self.plugin_eval_calls.append(argv)
            return _completed(argv)
        if argv[:2] == ["docker", "build"]:
            self.builds.append(argv)
            self.build_kwargs.append(dict(kwargs))
            return _completed(argv, self.build_code)
        if argv[:2] == ["docker", "tag"]:
            return _completed(argv)
        if argv[:3] == ["docker", "image", "inspect"]:
            return _completed(argv, out=self.digest + "\n")
        if argv[1:3] == ["eval", "run"]:
            self.calls.append(argv)
            self.envs.append(dict(kwargs.get("env") or {}))  # type: ignore[call-overload]
            task, arm = argv[argv.index("--include") + 1], argv[argv.index("--agent") + 1]
            index = self.counts[(task, arm)] = self.counts.get((task, arm), 0) + 1
            result = self.plan(task, arm, index) if callable(self.plan) else _result()
            if result is not None:
                job = Path(argv[argv.index("--jobs-dir") + 1]) / "job" / f"{task}__x"
                job.mkdir(parents=True)
                (job / "result.json").write_text(json.dumps(result), encoding="utf-8")
            return _completed(argv)
        return _completed(argv)


def _repo_with_tasks(root: Path, *names: str) -> Path:
    for name in names:
        task = root / "bench" / "layer2" / "tasks" / name
        task.mkdir(parents=True)
        (task / "task.md").write_text("---\n---\nprompt\n", encoding="utf-8")
    return root


class RunLayer2Test(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.repo = _repo_with_tasks(self.tmp / "repo", "t1", "t2")
        self.out = self.tmp / "out"

    def _run(self, fake: FakeBench, trials: int = 3, task: str | None = None) -> list[Trial]:
        with mock.patch.object(run.subprocess, "run", fake):
            return run.run_layer2(self.repo, self.out, trials, task)

    def test_every_call_uses_the_default_harness_and_the_docker_sandbox(self) -> None:
        fake = FakeBench()
        self._run(fake, trials=1)
        self.assertEqual(len(fake.calls), 6)
        for call in fake.calls:
            self.assertNotIn("--harness", call)
            self.assertNotIn("native", call)
            self.assertNotIn("--allow-task-processes-with-credentials", call)
            self.assertEqual(call[call.index("--sandbox") + 1], "docker")
            self.assertEqual(call[1:3], ["eval", "run"])

    def test_runs_each_task_in_each_arm_for_each_trial(self) -> None:
        fake = FakeBench()
        trials = self._run(fake, trials=2)
        self.assertEqual(len(trials), 12)
        pairs = {(c[c.index("--include") + 1], c[c.index("--agent") + 1]) for c in fake.calls}
        self.assertEqual(pairs, {(t, a) for t in ("t1", "t2") for a in run.ARMS})

    def test_each_trial_has_its_own_jobs_dir_below_out(self) -> None:
        fake = FakeBench()
        self._run(fake, trials=2, task="t1")
        dirs = [Path(c[c.index("--jobs-dir") + 1]) for c in fake.calls]
        self.assertEqual(len(set(dirs)), len(dirs))
        for directory in dirs:
            self.assertTrue(directory.is_relative_to(self.out.resolve()))

    def test_task_glob_selects_tasks(self) -> None:
        fake = FakeBench()
        self._run(fake, trials=1, task="t2*")
        self.assertEqual({c[c.index("--include") + 1] for c in fake.calls}, {"t2"})

    def test_no_matching_task_stops_the_run(self) -> None:
        with self.assertRaises(run.RunStopped):
            self._run(FakeBench(), task="nothing*")

    def test_child_env_points_at_the_arm_manifests(self) -> None:
        fake = FakeBench()
        self._run(fake, trials=1, task="t1")
        expected = str(self.repo / "bench" / "layer2" / "agents")
        self.assertEqual({e["BENCHFLOW_AGENTS_DIR"] for e in fake.envs}, {expected})

    def test_no_token_reaches_an_argument(self) -> None:
        fake = FakeBench()
        value = "tok-" + "z" * 24
        with mock.patch.dict(os.environ, {"CLAUDE_CODE_OAUTH_TOKEN": value}):
            self._run(fake, trials=1, task="t1")
        self.assertFalse(any(value in arg for call in fake.calls for arg in call))
        self.assertEqual({e["CLAUDE_CODE_OAUTH_TOKEN"] for e in fake.envs}, {value})

    def test_trials_carry_reward_and_arm(self) -> None:
        fake = FakeBench(lambda task, arm, index: _result(0.5 if arm == "arm-a-plain" else 1.0))
        trials = self._run(fake, trials=1, task="t1")
        self.assertEqual(
            {t.arm: t.reward for t in trials},
            {"arm-a-plain": 0.5, "arm-b-inline": 1.0, "arm-c-external": 1.0},
        )

    def test_image_build_failure_stops_the_run_with_one_infra_trial_per_planned_trial(self) -> None:
        fake = FakeBench(build_code=1)
        with (
            mock.patch.object(run.subprocess, "run", fake),
            self.assertRaises(run.RunStopped) as raised,
        ):
            run.run_layer2(self.repo, self.out, 3, None)
        trials = raised.exception.trials
        self.assertEqual(len(trials), 18)
        self.assertTrue(all(t.infra and t.reward is None for t in trials))
        self.assertEqual(fake.calls, [])

    def test_every_call_disables_benchflow_retries(self) -> None:
        fake = FakeBench()
        self._run(fake, trials=1, task="t1")
        for call in fake.calls:
            self.assertEqual(call[call.index("--retry-attempts") + 1], "0")

    def test_existing_trial_directory_stops_the_run(self) -> None:
        (self.out / "layer2" / "arm-a-plain" / "t1" / "trial-01").mkdir(parents=True)
        fake = FakeBench()
        with mock.patch.object(run.subprocess, "run", fake), self.assertRaises(run.RunStopped):
            run.run_layer2(self.repo, self.out, 1, "t1")
        self.assertEqual(fake.calls, [])

    def test_an_attempt_with_two_result_files_is_one_infra_trial(self) -> None:
        class Two(FakeBench):
            def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                done = super().__call__(argv, **kwargs)
                if argv[1:3] == ["eval", "run"]:
                    task = argv[argv.index("--include") + 1]
                    job = Path(argv[argv.index("--jobs-dir") + 1]) / "job" / f"{task}__retry"
                    job.mkdir(parents=True)
                    (job / "result.json").write_text(json.dumps(_result()), encoding="utf-8")
                return done

        trials = self._run(Two(), trials=1, task="t1")
        self.assertEqual(len(trials), 3)
        self.assertTrue(all(t.infra for t in trials))

    def test_quota_words_in_the_output_count_when_there_is_no_result_file(self) -> None:
        class Quiet(FakeBench):
            def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                if argv[1:3] == ["eval", "run"]:
                    super().__call__(argv, **kwargs)
                    return _completed(argv, 1, err="Error: usage limit reached")
                return super().__call__(argv, **kwargs)

        fake = Quiet(lambda task, arm, index: None)
        with (
            mock.patch.object(run.subprocess, "run", fake),
            self.assertRaises(run.RunStopped) as raised,
        ):
            run.run_layer2(self.repo, self.out, 3, "t1")
        self.assertEqual(len(fake.calls), 2)
        self.assertTrue(all(t.quota and t.infra for t in raised.exception.trials))

    def test_a_log_write_failure_does_not_change_the_quota_classification(self) -> None:
        real = Path.write_text

        def failing(path: Path, *args: object, **kwargs: object) -> int:
            if path.name == "bench.log":
                raise OSError("disk full")
            return real(path, *args, **kwargs)  # type: ignore[arg-type]

        fake = FakeBench(lambda task, arm, index: _result(None, error="429 rate limit"))
        with (
            mock.patch.object(run.subprocess, "run", fake),
            mock.patch.object(Path, "write_text", failing),
            self.assertRaises(run.RunStopped) as raised,
        ):
            run.run_layer2(self.repo, self.out, 3, "t1")
        self.assertEqual(len(fake.calls), 2)
        self.assertTrue(all(t.quota for t in raised.exception.trials))

    def test_a_launch_failure_between_two_quota_errors_resets_the_streak(self) -> None:
        state = {"n": 0}

        class Flaky(FakeBench):
            def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                if argv[1:3] == ["eval", "run"]:
                    state["n"] += 1
                    if state["n"] == 2:
                        raise FileNotFoundError("bench")
                return super().__call__(argv, **kwargs)

        fake = Flaky(lambda task, arm, index: _result(None, error="rate limit"))
        with (
            mock.patch.object(run.subprocess, "run", fake),
            self.assertRaises(run.RunStopped) as raised,
        ):
            run.run_layer2(self.repo, self.out, 4, "t1")
        # quota, launch failure, quota, quota: stops at the 4th attempt, not the 3rd.
        self.assertEqual(len(raised.exception.trials), 4)

    def test_quota_streak_spans_the_first_pass_and_the_rerun(self) -> None:
        first = [_t("t1", "arm-a-plain", 0.0)] * 2 + [
            Trial("layer2", "t1", "arm-a-plain", None, True, quota=True)
        ]
        flags = [Flag("layer2", "t1", "arm-a-plain", 1.0, 0.0)]
        fake = FakeBench(lambda task, arm, index: _result(None, error="429 rate limit"))
        with mock.patch.object(run.subprocess, "run", fake), self.assertRaises(run.RunStopped):
            run.rerun_flagged(self.repo, self.out, first, flags)
        self.assertEqual(len(fake.calls), 1)

    def test_trial_without_a_result_file_is_an_infra_trial(self) -> None:
        fake = FakeBench(lambda task, arm, index: None)
        trials = self._run(fake, trials=1, task="t1")
        self.assertEqual(len(trials), 3)
        self.assertTrue(all(t.infra for t in trials))

    def test_error_trials_are_infra_and_do_not_stop_the_run(self) -> None:
        errors = ("timed out after 300s", "auth failed", "daemon did not start")
        fake = FakeBench(lambda task, arm, index: _result(None, error=errors[index % 3]))
        trials = self._run(fake, trials=3, task="t1")
        self.assertEqual(len(trials), 9)
        self.assertTrue(all(t.infra for t in trials))

    def test_two_quota_errors_in_a_row_stop_the_run_with_the_partial_trials(self) -> None:
        def plan(task: str, arm: str, index: int) -> dict:
            return _result(None, error="429 rate limit") if index >= 2 else _result()

        fake = FakeBench(plan)
        with (
            mock.patch.object(run.subprocess, "run", fake),
            self.assertRaises(run.RunStopped) as raised,
        ):
            run.run_layer2(self.repo, self.out, 3, "t1")
        self.assertEqual(len(fake.calls), 3)
        self.assertEqual(len(raised.exception.trials), 3)
        self.assertEqual([t.infra for t in raised.exception.trials], [False, True, True])

    def test_usage_limit_info_counts_as_a_quota_error(self) -> None:
        def plan(task: str, arm: str, index: int) -> dict:
            return {**_result(None, error="agent failed"), "usage_limit_info": {"kind": "plan"}}

        with (
            mock.patch.object(run.subprocess, "run", FakeBench(plan)),
            self.assertRaises(run.RunStopped),
        ):
            run.run_layer2(self.repo, self.out, 3, "t1")

    def test_one_quota_error_between_good_trials_does_not_stop_the_run(self) -> None:
        def plan(task: str, arm: str, index: int) -> dict:
            return _result(None, error="usage limit reached") if index == 2 else _result()

        trials = self._run(FakeBench(plan), trials=3, task="t1")
        self.assertEqual(len(trials), 9)
        self.assertEqual(sum(t.infra for t in trials), 3)

    def test_bench_that_cannot_start_gives_an_infra_trial(self) -> None:
        def launch(argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
            if argv[1:3] == ["eval", "run"]:
                raise FileNotFoundError("bench")
            return FakeBench()(argv, **kwargs)

        with mock.patch.object(run.subprocess, "run", launch):
            trials = run.run_layer2(self.repo, self.out, 1, "t1")
        self.assertEqual(len(trials), 3)
        self.assertTrue(all(t.infra for t in trials))


_GIT_REDIRECTS = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE")


def _git_environment() -> dict[str, str]:
    """The environment for a Git call in a test: no redirecting variable, no user configuration."""
    env = {k: v for k, v in os.environ.items() if k not in _GIT_REDIRECTS}
    return env | {"GIT_CONFIG_GLOBAL": os.devnull, "GIT_CONFIG_SYSTEM": os.devnull}


def _git(repo: Path, *args: str) -> None:
    env = _git_environment()
    cmd = ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args]
    subprocess.run(cmd, env=env, check=True, capture_output=True)


@unittest.skipUnless(shutil.which("git"), "git is not on PATH")
class ImageContextTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = Path(tmp.name) / "repo"
        for name, text in (
            (".gitignore", ".claude/\n.refract/\n"),
            ("server/pyproject.toml", "tracked"),
            ("plugin/tracked.txt", "tracked"),
            ("plugin/gone.txt", "removed after the commit"),
        ):
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(text, encoding="utf-8")
        _git(self.repo.parent / "repo", "init", "-q")
        _git(self.repo, "add", ".")
        _git(self.repo, "commit", "-q", "-m", "seed")
        (self.repo / "plugin" / "gone.txt").unlink()
        for name in ("plugin/.claude/.credentials.json", "server/.refract/config.toml"):
            path = self.repo / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("secret-value", encoding="utf-8")
        (self.repo / "plugin" / "untracked.txt").write_text("new", encoding="utf-8")

    def _names(self) -> list[str]:
        buffer = io.BytesIO()
        run._write_context(self.repo, buffer)
        buffer.seek(0)
        with tarfile.open(fileobj=buffer) as archive:
            return sorted(archive.getnames())

    def test_context_holds_tracked_and_untracked_files_and_no_ignored_file(self) -> None:
        names = self._names()
        self.assertIn("server/pyproject.toml", names)
        self.assertIn("plugin/tracked.txt", names)
        self.assertIn("plugin/untracked.txt", names)
        self.assertIn(".gitignore", names)
        self.assertNotIn("plugin/.claude/.credentials.json", names)
        self.assertNotIn("server/.refract/config.toml", names)

    def test_context_is_a_gnu_format_tar_that_the_docker_cli_detects_as_an_archive(self) -> None:
        buffer = io.BytesIO()
        run._write_context(self.repo, buffer)
        self.assertEqual(buffer.getvalue()[257:265], b"ustar  \x00")

    def test_context_skips_a_listed_file_that_no_longer_exists(self) -> None:
        self.assertNotIn("plugin/gone.txt", self._names())

    def test_context_never_holds_the_ignored_secret_value(self) -> None:
        buffer = io.BytesIO()
        run._write_context(self.repo, buffer)
        self.assertNotIn(b"secret-value", buffer.getvalue())


def _symlink(link: Path, target: Path, directory: bool = False) -> None:
    """Create a symlink, or skip the test when the platform cannot."""
    try:
        link.symlink_to(target, target_is_directory=directory)
    except OSError:
        raise unittest.SkipTest("symlinks are not available") from None


def _new_repo(root: Path, files: dict[str, str]) -> Path:
    repo = root / "repo"
    for name, text in files.items():
        path = repo / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text, encoding="utf-8")
    _git(repo, "init", "-q")
    _git(repo, "add", ".")
    _git(repo, "commit", "-q", "-m", "seed")
    return repo


@unittest.skipUnless(shutil.which("git"), "git is not on PATH")
class ImageContextSafetyTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)

    def _tar(self, repo: Path) -> tuple[bytes, tarfile.TarFile]:
        buffer = io.BytesIO()
        run._write_context(repo, buffer)
        buffer.seek(0)
        return buffer.getvalue(), tarfile.open(fileobj=io.BytesIO(buffer.getvalue()))

    def test_a_path_below_a_symlinked_directory_is_never_read_through_the_link(self) -> None:
        repo = _new_repo(self.tmp, {"real/data.txt": "inside", "keep.txt": "keep"})
        outside = self.tmp / "outside"
        outside.mkdir()
        (outside / "data.txt").write_text("outside-marker", encoding="utf-8")
        shutil.rmtree(repo / "real")
        _symlink(repo / "real", outside, directory=True)
        data, archive = self._tar(repo)
        with archive:
            names = archive.getnames()
            self.assertNotIn("real/data.txt", names)
            self.assertIn("keep.txt", names)
            self.assertTrue(archive.getmember("real").issym())
            self.assertEqual(archive.getmember("real").linkname, str(outside))
        self.assertNotIn(b"outside-marker", data)

    def test_a_tracked_symlink_is_added_as_a_symlink(self) -> None:
        repo = _new_repo(self.tmp, {"plugin/a.txt": "a"})
        outside = self.tmp / "outside.txt"
        outside.write_text("outside-marker", encoding="utf-8")
        _symlink(repo / "plugin" / "link.txt", outside)
        _git(repo, "add", ".")
        data, archive = self._tar(repo)
        with archive:
            self.assertTrue(archive.getmember("plugin/link.txt").issym())
        self.assertNotIn(b"outside-marker", data)

    def test_the_symlink_tests_skip_when_symlinks_are_unavailable(self) -> None:
        names = (
            "test_a_path_below_a_symlinked_directory_is_never_read_through_the_link",
            "test_a_tracked_symlink_is_added_as_a_symlink",
        )
        suite = unittest.TestSuite(type(self)(name) for name in names)
        result = unittest.TestResult()
        with mock.patch.object(Path, "symlink_to", side_effect=OSError("no symlinks")):
            suite.run(result)
        self.assertEqual((len(result.errors), len(result.failures)), (0, 0))
        self.assertEqual(len(result.skipped), 2)

    def test_inherited_git_variables_cannot_redirect_the_context(self) -> None:
        decoy = _new_repo(self.tmp / "decoy-root", {"decoy.txt": "decoy"})
        repo = _new_repo(self.tmp / "real-root", {"real.txt": "real"})
        poisoned = {
            "GIT_DIR": str(decoy / ".git"),
            "GIT_WORK_TREE": str(decoy),
            "GIT_INDEX_FILE": str(decoy / ".git" / "index"),
        }
        with mock.patch.dict(os.environ, poisoned):
            _, archive = self._tar(repo)
        with archive:
            names = archive.getnames()
        self.assertIn("real.txt", names)
        self.assertNotIn("decoy.txt", names)

    def test_the_git_calls_of_build_image_carry_no_redirecting_variable(self) -> None:
        fake = FakeBench()
        poisoned = {name: "/nowhere" for name in _GIT_REDIRECTS}
        with mock.patch.dict(os.environ, poisoned), mock.patch.object(run.subprocess, "run", fake):
            run.build_image(run.REPO)
        self.assertTrue(fake.git_envs)
        for env in fake.git_envs:
            self.assertIsNotNone(env)
            for name in _GIT_REDIRECTS:
                self.assertNotIn(name, env or {})

    def test_the_test_helper_ignores_inherited_git_variables(self) -> None:
        other = _new_repo(self.tmp / "other-root", {"other.txt": "other"})
        poisoned = {"GIT_DIR": str(other / ".git"), "GIT_WORK_TREE": str(other)}
        with mock.patch.dict(os.environ, poisoned):
            repo = _new_repo(self.tmp / "real-root", {"real.txt": "real"})
            listings = [
                subprocess.run(
                    ["git", "-C", str(path), "ls-files"],
                    env=_git_environment(),
                    capture_output=True,
                    text=True,
                    check=True,
                ).stdout.split()
                for path in (repo, other)
            ]
        self.assertEqual(listings, [["real.txt"], ["other.txt"]])


class _GitRealDockerFake:
    """Runs git for real and records every other command without running it."""

    def __init__(self) -> None:
        self.others: list[list[str]] = []
        self.stdin_data: list[bytes] = []

    def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
        argv = [str(a) for a in argv]
        if argv[:1] == ["git"]:
            return _REAL_RUN(argv, **kwargs)  # type: ignore[call-overload]
        self.others.append(argv)
        stdin = kwargs.get("stdin")
        if argv[:2] == ["docker", "build"] and hasattr(stdin, "read"):
            self.stdin_data.append(stdin.read())  # type: ignore[union-attr]
        return _completed(argv, out="sha256:feed\n")


@unittest.skipUnless(shutil.which("git"), "git is not on PATH")
class ImageSecretScanTest(unittest.TestCase):
    TOKEN = "t0ken" + "x" * 24

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.repo = _new_repo(
            Path(tmp.name),
            {"plugin/ok.txt": "fine", "plugin/notes.txt": f"value {self.TOKEN} end"},
        )
        (self.repo / "plugin" / "later.txt").write_text("sk-ant-" + _rep("a", 30), encoding="utf-8")

    def _image(self, fake: _GitRealDockerFake) -> tuple[int, str]:
        buffer = io.StringIO()
        with (
            mock.patch.object(run, "REPO", self.repo),
            mock.patch.object(run.subprocess, "run", fake),
            mock.patch.object(run.shutil, "which", return_value="/bin/docker"),
            mock.patch.dict(os.environ, {"BENCH_TEST_TOKEN": self.TOKEN}),
            contextlib.redirect_stdout(buffer),
        ):
            code = run.main(["image"])
        return code, buffer.getvalue()

    def test_a_secret_in_a_listed_file_stops_the_build_and_the_command_returns_two(self) -> None:
        fake = _GitRealDockerFake()
        code, _ = self._image(fake)
        self.assertEqual(code, 2)
        self.assertEqual([c for c in fake.others if c[:2] == ["docker", "build"]], [])

    def test_the_message_names_the_paths_and_never_a_value(self) -> None:
        code, out = self._image(_GitRealDockerFake())
        self.assertEqual(code, 2)
        self.assertIn("plugin/notes.txt", out)
        self.assertIn("plugin/later.txt", out)
        self.assertNotIn("plugin/ok.txt", out)
        self.assertNotIn(self.TOKEN, out)
        self.assertNotIn("sk-ant-" + _rep("a", 30), out)
        self.assertNotIn("BENCH_TEST_TOKEN", out)

    def test_the_scan_covers_the_bytes_that_go_to_docker(self) -> None:
        (self.repo / "plugin" / "notes.txt").write_text("clean", encoding="utf-8")
        (self.repo / "plugin" / "later.txt").write_text("clean", encoding="utf-8")
        real = run._write_context

        def late(repo: Path, fileobj: object, names: list[str] | None = None) -> None:
            # A file changes after it was listed and before the archive is written.
            (repo / "plugin" / "ok.txt").write_text(f"x {self.TOKEN}", encoding="utf-8")
            real(repo, fileobj, names)  # type: ignore[arg-type]

        fake = _GitRealDockerFake()
        with mock.patch.object(run, "_write_context", late):
            code, out = self._image(fake)
        self.assertEqual(code, 2)
        self.assertIn("plugin/ok.txt", out)
        self.assertNotIn(self.TOKEN, out)
        self.assertEqual([c for c in fake.others if c[:2] == ["docker", "build"]], [])

    def test_the_same_archive_is_scanned_and_sent(self) -> None:
        (self.repo / "plugin" / "notes.txt").write_text("clean", encoding="utf-8")
        (self.repo / "plugin" / "later.txt").write_text("clean", encoding="utf-8")
        fake = _GitRealDockerFake()
        code, _ = self._image(fake)
        self.assertEqual(code, 0)
        with tarfile.open(fileobj=io.BytesIO(fake.stdin_data[0])) as archive:
            self.assertIn("plugin/ok.txt", archive.getnames())

    def test_a_symlink_to_a_file_with_a_secret_is_not_read_through_the_link(self) -> None:
        (self.repo / "plugin" / "notes.txt").write_text("clean", encoding="utf-8")
        (self.repo / "plugin" / "later.txt").write_text("clean", encoding="utf-8")
        outside = self.repo.parent / "outside.txt"
        outside.write_text(self.TOKEN, encoding="utf-8")
        _symlink(self.repo / "plugin" / "link.txt", outside)
        fake = _GitRealDockerFake()
        code, out = self._image(fake)
        self.assertEqual(code, 0, out)
        self.assertEqual(len([c for c in fake.others if c[:2] == ["docker", "build"]]), 1)
        self.assertNotIn(self.TOKEN.encode(), fake.stdin_data[0])

    def test_a_regular_member_that_cannot_be_scanned_stops_the_build(self) -> None:
        (self.repo / "plugin" / "notes.txt").write_text("clean", encoding="utf-8")
        (self.repo / "plugin" / "later.txt").write_text("clean", encoding="utf-8")

        def unreadable_first(paths: list[Path], env: object) -> list[tuple[Path, str]]:
            return [(paths[0], "unreadable")]

        fake = _GitRealDockerFake()
        with mock.patch.object(run, "scan_secrets", unreadable_first):
            code, out = self._image(fake)
        self.assertEqual(code, 2)
        self.assertEqual([c for c in fake.others if c[:2] == ["docker", "build"]], [])
        self.assertIn("cannot be scanned", out)
        self.assertIn("plugin/later.txt", out)
        self.assertNotIn("plugin/ok.txt", out)
        self.assertNotIn("plugin/notes.txt", out)

    def test_a_clean_tree_still_builds(self) -> None:
        (self.repo / "plugin" / "notes.txt").write_text("clean", encoding="utf-8")
        (self.repo / "plugin" / "later.txt").write_text("clean", encoding="utf-8")
        fake = _GitRealDockerFake()
        code, _ = self._image(fake)
        self.assertEqual(code, 0)
        self.assertEqual(len([c for c in fake.others if c[:2] == ["docker", "build"]]), 1)


class ImageCommandTest(unittest.TestCase):
    def _main(self, fake: FakeBench) -> tuple[int, str]:
        buffer = io.StringIO()
        with (
            mock.patch.object(run.subprocess, "run", fake),
            mock.patch.object(run.shutil, "which", return_value="/bin/docker"),
            contextlib.redirect_stdout(buffer),
        ):
            code = run.main(["image"])
        return code, buffer.getvalue()

    def test_image_command_prints_the_image_id_and_returns_zero(self) -> None:
        code, out = self._main(FakeBench(digest="sha256:feed"))
        self.assertEqual(code, 0)
        self.assertIn("sha256:feed", out)

    def test_failed_build_prints_a_fixed_message_and_returns_two(self) -> None:
        code, out = self._main(FakeBench(build_code=1))
        self.assertEqual(code, 2)
        self.assertIn("image build exited with code 1", out)


class BuildImageTest(unittest.TestCase):
    def test_build_reads_the_context_from_stdin_and_returns_the_digest(self) -> None:
        fake = FakeBench(digest="sha256:feed")
        with mock.patch.object(run.subprocess, "run", fake):
            self.assertEqual(run.build_image(run.REPO), "sha256:feed")
        self.assertEqual(
            fake.builds,
            [
                [
                    "docker",
                    "build",
                    "-t",
                    "refract-bench:current",
                    "-t",
                    "refract-bench:abc123",
                    "-f",
                    "bench/layer2/image/Dockerfile",
                    "-",
                ]
            ],
        )
        self.assertIn("stdin", fake.build_kwargs[0])

    def test_sha_tag_and_docker_use_the_same_absolute_repo_from_another_directory(self) -> None:
        fake = FakeBench()
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "checkout"
            repo.mkdir()
            cwd = os.getcwd()
            os.chdir(tmp)
            try:
                with mock.patch.object(run.subprocess, "run", fake):
                    run.build_image(Path("checkout"))
            finally:
                os.chdir(cwd)
            expected = str(repo.resolve())
        self.assertTrue(fake.git_calls)
        for call in fake.git_calls:
            self.assertEqual(call[:3], ["git", "-C", expected])
        self.assertEqual(fake.build_kwargs[0]["cwd"], repo.resolve())

    def test_failed_build_raises_run_stopped(self) -> None:
        with (
            mock.patch.object(run.subprocess, "run", FakeBench(build_code=1)),
            self.assertRaises(run.RunStopped),
        ):
            run.build_image(run.REPO)

    def test_missing_docker_raises_run_stopped(self) -> None:
        with (
            mock.patch.object(run.subprocess, "run", side_effect=FileNotFoundError("docker")),
            self.assertRaises(run.RunStopped),
        ):
            run.build_image(run.REPO)

    def test_empty_digest_raises_run_stopped(self) -> None:
        with (
            mock.patch.object(run.subprocess, "run", FakeBench(digest="")),
            self.assertRaises(run.RunStopped),
        ):
            run.build_image(run.REPO)


class RerunRuleTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.repo = _repo_with_tasks(self.tmp / "repo", "t1")
        self.out = self.tmp / "out"

    def _baseline(self, mean: float) -> dict:
        trials = [_t("t1", arm, mean) for arm in run.ARMS for _ in range(3)]
        return run.summarize(trials, "old", {})

    def test_rerun_runs_three_more_trials_only_for_flagged_layer2_cells(self) -> None:
        first = [_t("t1", "arm-a-plain", 1.0)] * 3 + [_t("t1", "arm-b-inline", 0.0)] * 3
        flags = [
            Flag("layer2", "t1", "arm-b-inline", 1.0, 0.0),
            Flag("layer1", "case", "with", 1.0, 0.0),
            Flag("aggregate", "aggregate", "arm-b-inline", 1.0, 0.0),
        ]
        fake = FakeBench()
        with mock.patch.object(run.subprocess, "run", fake):
            result = run.rerun_flagged(self.repo, self.out, first, flags)
        self.assertEqual(len(fake.calls), 3)
        self.assertEqual({c[c.index("--agent") + 1] for c in fake.calls}, {"arm-b-inline"})
        self.assertEqual(len(result), 9)

    def test_rerun_without_a_layer2_flag_runs_nothing(self) -> None:
        fake = FakeBench()
        first = [_t("t1", "arm-a-plain", 1.0)]
        with mock.patch.object(run.subprocess, "run", fake):
            result = run.rerun_flagged(
                self.repo, self.out, first, [Flag("layer1", "c", "with", 1, 0)]
            )
        self.assertEqual((fake.calls, result), ([], first))

    def test_rerun_trials_use_new_job_directories(self) -> None:
        fake = FakeBench()
        first = [_t("t1", "arm-a-plain", 0.0)] * 3
        flags = [Flag("layer2", "t1", "arm-a-plain", 1.0, 0.0)]
        with mock.patch.object(run.subprocess, "run", fake):
            run.rerun_flagged(self.repo, self.out, first, flags)
        dirs = [c[c.index("--jobs-dir") + 1] for c in fake.calls]
        self.assertTrue(all(d.endswith(("trial-04", "trial-05", "trial-06")) for d in dirs))

    def _layer2_flags(self, trials: list[Trial], base: dict) -> list[Flag]:
        return run.layer2_drops(run.summarize(trials, "s", {}), base)

    def test_cell_that_stays_low_after_the_rerun_is_still_flagged(self) -> None:
        first = [_t("t1", "arm-b-inline", 0.0)] * 3
        base = self._baseline(1.0)
        flags = self._layer2_flags(first, base)
        self.assertEqual([f.arm for f in flags], ["arm-b-inline"])
        with mock.patch.object(run.subprocess, "run", FakeBench(lambda t, a, i: _result(1.0))):
            both = run.rerun_flagged(self.repo, self.out, first, flags)
        (remaining,) = self._layer2_flags(both, base)
        self.assertEqual(remaining.current, 0.5)

    def test_cell_that_recovers_in_the_rerun_is_no_longer_flagged(self) -> None:
        first = [_t("t1", "arm-b-inline", 1.0)] * 2 + [_t("t1", "arm-b-inline", 0.0)]
        base = self._baseline(1.0)
        flags = self._layer2_flags(first, base)
        self.assertEqual([f.arm for f in flags], ["arm-b-inline"])
        with mock.patch.object(run.subprocess, "run", FakeBench(lambda t, a, i: _result(1.0))):
            both = run.rerun_flagged(self.repo, self.out, first, flags)
        self.assertEqual(self._layer2_flags(both, base), [])

    def test_quota_stop_in_a_rerun_keeps_every_earlier_trial(self) -> None:
        first = [_t("t1", "arm-a-plain", 0.0)] * 3
        flags = [Flag("layer2", "t1", "arm-a-plain", 1.0, 0.0)]
        fake = FakeBench(lambda task, arm, index: _result(None, error="rate limit"))
        with (
            mock.patch.object(run.subprocess, "run", fake),
            self.assertRaises(run.RunStopped) as raised,
        ):
            run.rerun_flagged(self.repo, self.out, first, flags)
        self.assertEqual(len(raised.exception.trials), 5)
        self.assertEqual(raised.exception.trials[:3], first)


class MainLayer2Test(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.repo = _repo_with_tasks(self.tmp / "repo", "t1")
        self.out = self.tmp / "out"

    def _main(
        self,
        fake: object,
        *args: str,
        command: str = "layer2",
        tools: tuple[str, ...] = ("claude", "docker", "bench", "codex"),
        env: dict[str, str] | None = None,
        baseline: Path | None = None,
    ) -> tuple[int, str]:
        def which(name: str, path: str | None = None) -> str | None:
            return f"/bin/{name}" if name in tools else None

        environment = {"CLAUDE_CODE_OAUTH_TOKEN": "x" * 8, **(env or {})}
        buffer = io.StringIO()
        with (
            mock.patch.object(run, "REPO", self.repo),
            mock.patch.object(run.subprocess, "run", fake),
            mock.patch.object(run.shutil, "which", side_effect=which),
            mock.patch.object(run, "default_baseline", return_value=baseline),
            mock.patch.dict(os.environ, environment),
            contextlib.redirect_stdout(buffer),
        ):
            code = run.main([command, "--out", str(self.out), *args])
        return code, buffer.getvalue()

    def _summary(self) -> dict:
        return json.loads((self.out / "summary.json").read_text(encoding="utf-8"))

    def test_layer2_writes_a_summary_with_the_tool_versions_and_image_digest(self) -> None:
        class Fake(FakeBench):
            def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                if argv[1:] == ["--version"]:
                    return _completed(argv, out=f"{argv[0]} 9.9.9\n")
                return super().__call__(argv, **kwargs)

        code, _ = self._main(Fake(digest="sha256:cafe"), "--trials", "1")
        self.assertEqual(code, 0)
        versions = self._summary()["versions"]
        self.assertEqual(versions["bench"], "bench 9.9.9")
        self.assertEqual(versions["codex"], "codex 9.9.9")
        self.assertEqual(versions["image"], "sha256:cafe")
        self.assertEqual(set(self._summary()["layer2"]["t1"]), set(run.ARMS))

    def test_build_failure_writes_the_infra_summary_and_returns_two(self) -> None:
        fake = FakeBench(build_code=1)
        code, out = self._main(fake, "--trials", "2")
        self.assertEqual(code, 2)
        self.assertIn("Run stopped: image build exited with code 1", out)
        cell = self._summary()["layer2"]["t1"]["arm-a-plain"]
        self.assertEqual((cell["infra"], cell["trials"]), (2, 0))
        self.assertEqual(fake.calls, [])

    def test_summary_records_the_id_that_build_image_returned(self) -> None:
        class Moving(FakeBench):
            def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                if argv[:3] == ["docker", "image", "inspect"]:
                    self.inspects = getattr(self, "inspects", 0) + 1
                    return _completed(argv, out=f"sha256:id{self.inspects}\n")
                return super().__call__(argv, **kwargs)

        fake = Moving()
        code, _ = self._main(fake, "--trials", "1")
        self.assertEqual(code, 0)
        self.assertEqual(self._summary()["versions"]["image"], "sha256:id1")
        self.assertEqual(fake.inspects, 1)

    def test_default_trials_is_three(self) -> None:
        fake = FakeBench()
        self._main(fake)
        self.assertEqual(len(fake.calls), 9)

    def test_trials_below_one_is_rejected(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            self._main(FakeBench(), "--trials", "0")

    def test_missing_prerequisite_returns_two_before_any_call(self) -> None:
        fake = FakeBench()
        code, out = self._main(fake, tools=("claude", "docker"))
        self.assertEqual(code, 2)
        self.assertIn("bench", out)
        self.assertIn("codex", out)
        self.assertEqual((fake.builds, fake.calls), ([], []))

    def test_missing_token_returns_two(self) -> None:
        with mock.patch.dict(os.environ, {"CLAUDE_CODE_OAUTH_TOKEN": ""}):
            fake = FakeBench()
            buffer = io.StringIO()
            with (
                mock.patch.object(run.subprocess, "run", fake),
                mock.patch.object(run.shutil, "which", return_value="/bin/x"),
                contextlib.redirect_stdout(buffer),
            ):
                code = run.main(["layer2", "--out", str(self.out)])
        self.assertEqual(code, 2)
        self.assertIn("CLAUDE_CODE_OAUTH_TOKEN", buffer.getvalue())

    def test_layer2_does_not_need_claude_on_the_path(self) -> None:
        code, _ = self._main(FakeBench(), "--trials", "1", tools=("docker", "bench", "codex"))
        self.assertEqual(code, 0)

    def test_quota_stop_writes_the_partial_summary_and_returns_two(self) -> None:
        fake = FakeBench(lambda task, arm, index: _result(None, error="429 rate limit"))
        code, out = self._main(fake, "--trials", "3")
        self.assertEqual(code, 2)
        self.assertEqual(len(fake.calls), 2)
        self.assertIn("Run stopped", out)
        self.assertTrue((self.out / "summary.json").is_file())
        self.assertEqual(self._summary()["layer2"]["t1"]["arm-a-plain"]["infra"], 2)

    def test_dropped_cell_is_rerun_and_only_the_aggregate_flag_prints(self) -> None:
        base = {
            "layer2": {"t1": {a: {"mean": 1.0, "pass_rate": 1.0, "infra": 0} for a in run.ARMS}},
            "aggregate": {a: 1.0 for a in run.ARMS},
        }
        base_path = self.tmp / "base.json"
        base_path.write_text(json.dumps(base), encoding="utf-8")

        def plan(task: str, arm: str, index: int) -> dict:
            if arm == "arm-b-inline":
                return _result(0.0 if index <= 3 else 1.0)
            return _result(1.0)

        fake = FakeBench(plan)
        code, out = self._main(fake, "--trials", "3", baseline=base_path)
        # arm B: 3 zero trials, rerun, then 3 passing. The 6-trial mean and the aggregate are 0.5.
        self.assertEqual(len(fake.calls), 9 + 3)
        self.assertEqual(code, 1)
        self.assertEqual(out.count("FLAG aggregate aggregate arm-b-inline"), 1)
        self.assertNotIn("FLAG layer2", out)
        self.assertNotIn("arm-a-plain", out.replace("Results", ""))
        self.assertEqual(self._summary()["layer2"]["t1"]["arm-b-inline"]["trials"], 6)

    def test_rerun_that_recovers_leaves_no_flag(self) -> None:
        base = {
            "layer2": {"t1": {a: {"mean": 1.0, "pass_rate": 1.0, "infra": 0} for a in run.ARMS}},
        }
        base_path = self.tmp / "base.json"
        base_path.write_text(json.dumps(base), encoding="utf-8")

        def plan(task: str, arm: str, index: int) -> dict:
            return _result(0.0 if arm == "arm-b-inline" and index == 1 else 1.0)

        # Arm B: 0, 1, 1 gives mean 0.667, a drop of 0.333. The cell is flagged and rerun.
        # Three passing reruns give a 6-trial mean of 0.833. No flag remains.
        fake = FakeBench(plan)
        code, out = self._main(fake, "--trials", "3", baseline=base_path)
        self.assertEqual((code, len(fake.calls)), (0, 12))
        self.assertNotIn("FLAG", out)
        self.assertEqual(self._summary()["layer2"]["t1"]["arm-b-inline"]["trials"], 6)

    def test_all_runs_both_layers_into_one_summary(self) -> None:
        class Fake(FakeBench, FakeClaude):
            def __init__(self) -> None:
                FakeBench.__init__(self)
                FakeClaude.__init__(self, _doc())

            def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                if argv[1:3] == ["plugin", "eval"]:
                    return FakeClaude.__call__(self, argv, **kwargs)
                if argv[1:] == ["--version"]:
                    return _completed(argv, out=f"{argv[0]} 1.2.3\n")
                return FakeBench.__call__(self, argv, **kwargs)

        fake = Fake()
        (self.repo / "plugin").mkdir()
        (self.repo / "bench" / "layer1" / "cases").mkdir(parents=True)
        code, _ = self._main(fake, "--runs", "3", "--trials", "1", command="all")
        self.assertEqual(code, 0)
        summary = self._summary()
        self.assertIn("c1", summary["layer1"])
        self.assertIn("t1", summary["layer2"])
        self.assertEqual({"claude", "bench", "codex", "image"}, set(summary["versions"]))
        self.assertEqual(len(fake.eval_calls), 1)

    def test_all_with_a_task_glob_that_matches_nothing_stops_before_layer_one(self) -> None:
        fake = FakeBench()
        code, out = self._main(fake, "--task", "nothing*", command="all")
        self.assertEqual(code, 2)
        self.assertIn("no Layer 2 task matches", out)
        self.assertEqual(fake.plugin_eval_calls, [])
        self.assertEqual((fake.builds, fake.calls), ([], []))

    def test_all_writes_a_partial_summary_with_layer_one_when_layer_two_stops(self) -> None:
        class Fake(FakeBench, FakeClaude):
            def __init__(self) -> None:
                FakeBench.__init__(
                    self, lambda task, arm, index: _result(None, error="429 rate limit")
                )
                FakeClaude.__init__(self, _doc())

            def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                if argv[1:3] == ["plugin", "eval"]:
                    return FakeClaude.__call__(self, argv, **kwargs)
                if argv[1:] == ["--version"]:
                    return _completed(argv, out="v 1\n")
                return FakeBench.__call__(self, argv, **kwargs)

        (self.repo / "plugin").mkdir()
        (self.repo / "bench" / "layer1" / "cases").mkdir(parents=True)
        code, _ = self._main(Fake(), "--trials", "3", command="all")
        self.assertEqual(code, 2)
        summary = self._summary()
        self.assertIn("c1", summary["layer1"])
        self.assertEqual(summary["layer2"]["t1"]["arm-a-plain"]["infra"], 2)

    def test_all_needs_the_tools_of_both_layers(self) -> None:
        code, out = self._main(FakeBench(), command="all", tools=("docker", "bench", "codex"))
        self.assertEqual(code, 2)
        self.assertIn("claude", out)

    def test_secret_in_a_layer2_log_returns_three_and_deletes_the_file(self) -> None:
        value = "s3cr3t-" + "q" * 20

        class Fake(FakeBench):
            def __call__(self, argv: list[str], **kwargs: object) -> subprocess.CompletedProcess:
                if argv[1:3] == ["eval", "run"]:
                    jobs = Path(argv[argv.index("--jobs-dir") + 1])
                    jobs.mkdir(parents=True, exist_ok=True)
                    (jobs / "leak.txt").write_text(value, encoding="utf-8")
                return super().__call__(argv, **kwargs)

        code, out = self._main(Fake(), "--trials", "1", env={"BENCH_TEST_TOKEN": value})
        self.assertEqual(code, 3)
        self.assertNotIn(value, out)
        self.assertEqual(list(self.out.rglob("leak.txt")), [])


class MainInterruptTest(unittest.TestCase):
    """debt-1: the secret scan runs for every exit path of every subcommand."""

    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.out = Path(tmp.name) / "out"

    def _main(self, stray: str, env: dict[str, str]) -> int:
        fake = FakeClaude(_doc())

        def interrupt(out: Path) -> None:
            (out / "stray.txt").write_text(stray, encoding="utf-8")
            raise KeyboardInterrupt

        fake.before_return = interrupt
        with (
            mock.patch.object(run.subprocess, "run", fake),
            mock.patch.object(run.shutil, "which", return_value="/bin/claude"),
            mock.patch.object(run, "default_baseline", return_value=None),
            mock.patch.dict(os.environ, env),
            contextlib.redirect_stdout(io.StringIO()),
        ):
            return run.main(["layer1", "--out", str(self.out)])

    def test_interrupt_with_a_secret_in_the_out_dir_returns_three_and_deletes_it(self) -> None:
        value = "s3cr3t-" + "k" * 20
        code = self._main(value, {"BENCH_TEST_TOKEN": value})
        self.assertEqual(code, 3)
        self.assertFalse((self.out / "stray.txt").exists())

    def test_interrupt_without_a_secret_is_reraised_unchanged(self) -> None:
        with self.assertRaises(KeyboardInterrupt):
            self._main("harmless", {})
        self.assertTrue((self.out / "stray.txt").exists())


_AGENTS = _LAYER2 / "agents"
_IMAGE = _LAYER2 / "image"
_PROBE = _LAYER2 / "probes" / "simulated-user"
_MANIFEST_VARIES = {"name", "launch_cmd"}


def _manifests() -> dict[str, dict]:
    return {
        arm: tomllib.loads((_AGENTS / arm / "manifest.toml").read_text(encoding="utf-8"))
        for arm in run.ARMS
    }


class ArmManifestTest(unittest.TestCase):
    def setUp(self) -> None:
        self.manifests = _manifests()

    def test_names_match_the_arm_names_and_the_folder_names(self) -> None:
        self.assertEqual([m["name"] for m in self.manifests.values()], list(run.ARMS))

    def test_manifests_differ_only_in_name_and_launch_cmd(self) -> None:
        a, b, c = self.manifests.values()
        for other in (b, c):
            self.assertEqual(set(a), set(other))
            for key in set(a) - _MANIFEST_VARIES:
                self.assertEqual(a[key], other[key], key)

    def test_launch_cmd_differs_only_in_the_arm_argument(self) -> None:
        for arm, manifest in self.manifests.items():
            self.assertEqual(manifest["launch_cmd"], f"/opt/refract-bench/arm-launch.sh {arm}")

    def test_manifest_is_a_valid_acp_manifest_without_a_credential(self) -> None:
        for manifest in self.manifests.values():
            self.assertEqual(manifest["protocol"], "acp")
            for key in ("contract_version", "name", "install_cmd", "launch_cmd"):
                self.assertIn(key, manifest)
            self.assertEqual(manifest["requires_env"], ["CLAUDE_CODE_OAUTH_TOKEN"])
            self.assertEqual(manifest["model_route"], "agent")
            self.assertEqual(manifest["contract_version"], "1.1")
        text = "".join(
            (_AGENTS / arm / "manifest.toml").read_text(encoding="utf-8") for arm in run.ARMS
        )
        self.assertEqual(
            run.scan_secrets([_AGENTS / a / "manifest.toml" for a in run.ARMS], {}), []
        )
        self.assertNotIn("sk-ant", text)

    @unittest.skipUnless(shutil.which("bash"), "bash is not on PATH")
    def test_do_nothing_script_is_executable_and_changes_nothing(self) -> None:
        script = _AGENTS / "do-nothing.sh"
        self.assertTrue(os.access(script, os.X_OK))
        code = subprocess.run(["bash", str(script)], check=False).returncode
        self.assertEqual(code, 0)
        lines = [
            line
            for line in script.read_text(encoding="utf-8").splitlines()
            if line.strip() and not line.startswith("#")
        ]
        self.assertEqual(lines, ["exit 0"])


class ArmLaunchScriptTest(unittest.TestCase):
    def setUp(self) -> None:
        self.text = (_IMAGE / "arm-launch.sh").read_text(encoding="utf-8")

    def test_script_is_executable(self) -> None:
        self.assertTrue(os.access(_IMAGE / "arm-launch.sh", os.X_OK))

    def test_only_stderr_or_files_receive_output_before_the_exec(self) -> None:
        code = self.text.split("exec claude-agent-acp")[0]
        for line in code.splitlines():
            if re.match(r"\s*(echo|printf)\b", line) and "tr ':'" not in line:
                self.assertIn(">&2", line)
        self.assertTrue(self.text.rstrip().endswith("exec claude-agent-acp"))

    def test_arms_set_the_documented_executor_and_only_arm_c_adds_refract_to_path(self) -> None:
        self.assertIn(
            'executor=inline\n    [ "$arm" = arm-c-external ] && executor=external', self.text
        )
        self.assertEqual(self.text.count("/opt/refract-bin:$PATH"), 1)
        arm_c_block = self.text.split('if [ "$arm" = arm-c-external ]; then\n    PATH=')[1]
        self.assertIn("/opt/refract-bin:$PATH", arm_c_block.split("fi\n")[0])
        self.assertIn("refract serve", arm_c_block)
        self.assertIn("refract status", arm_c_block)
        self.assertIn("/opt/refract/bench/layer2/config/config.toml", arm_c_block)

    def test_script_holds_no_credential(self) -> None:
        self.assertNotIn("CLAUDE_CODE_OAUTH_TOKEN", self.text)
        self.assertNotIn("sk-ant", self.text)


class ImageFilesTest(unittest.TestCase):
    def setUp(self) -> None:
        self.dockerfile = (_IMAGE / "Dockerfile").read_text(encoding="utf-8")

    def test_image_installs_the_tools_and_the_server(self) -> None:
        for text in (
            "@anthropic-ai/claude-code@2.1.316",
            "@openai/codex@0.159.3",
            "@agentclientprotocol/claude-agent-acp@0.81.2",
            "uv sync --all-extras",
            "/opt/refract-bin/refract",
            "/opt/refract-bench/arm-launch.sh",
        ):
            self.assertIn(text, self.dockerfile)

    def test_refract_bin_is_not_on_the_default_path(self) -> None:
        for line in self.dockerfile.splitlines():
            if line.startswith(("ENV", "ARG")):
                self.assertNotIn("/opt/refract-bin", line)
                self.assertNotRegex(line, r"PATH=")

    def test_image_holds_no_token_variable(self) -> None:
        code = "\n".join(
            line for line in self.dockerfile.splitlines() if not line.lstrip().startswith("#")
        )
        self.assertNotRegex(code, r"(?i)(token|secret|api_key)")
        self.assertNotIn("sk-ant", self.dockerfile)

    def test_tree_stage_copies_only_the_allowlist(self) -> None:
        tree = self.dockerfile.split("FROM node:22-bookworm\n")[0]
        copies = [line.split()[1] for line in tree.splitlines() if line.startswith("COPY ")]
        self.assertEqual(
            copies,
            [
                ".claude-plugin",
                "plugin",
                "server",
                "bench/layer2/image/arm-launch.sh",
                "bench/layer2/config",
            ],
        )
        self.assertNotIn("COPY . ", self.dockerfile)

    def test_dockerignore_is_an_allowlist_that_leaves_out_private_material(self) -> None:
        text = (_IMAGE / "Dockerfile.dockerignore").read_text(encoding="utf-8")
        lines = [line for line in text.splitlines() if not line.startswith("#")]
        self.assertEqual(lines[0], "*")
        allowed = [line for line in lines if line.startswith("!")]
        self.assertEqual(
            allowed,
            [
                "!.claude-plugin",
                "!plugin",
                "!server",
                "!bench/layer2/image/arm-launch.sh",
                "!bench/layer2/config",
            ],
        )
        for path in ("**/node_modules", "**/.venv", "**/__pycache__"):
            self.assertIn(path, lines)
        for private in ("probes", "tasks", "docs", ".git"):
            self.assertFalse(any(private in line and line.startswith("!") for line in lines))

    def test_prune_stage_removes_dependency_and_cache_directories(self) -> None:
        tree = self.dockerfile.split("FROM node:22-bookworm\n")[0]
        for name in ("node_modules", ".venv", "__pycache__", ".pytest_cache", ".ruff_cache"):
            self.assertIn(name, tree)


class Layer2ConfigTest(unittest.TestCase):
    def setUp(self) -> None:
        self.text = (_LAYER2 / "config" / "config.toml").read_text(encoding="utf-8")
        self.config = tomllib.loads(self.text)

    def test_every_claude_target_isolates_the_worker(self) -> None:
        targets = [t for t in self.config["targets"] if t["backend"] == "claude"]
        self.assertTrue(targets)
        for target in targets:
            self.assertEqual(target["args"], ["--safe-mode", "--strict-mcp-config"])

    def test_config_holds_placeholders_and_no_credential(self) -> None:
        self.assertEqual(run.scan_secrets([_LAYER2 / "config" / "config.toml"], {}), [])
        self.assertNotRegex(self.text, r"(?im)^\s*[a-z_]*(token|secret|password|api_key)\s*=")
        for target in self.config["targets"]:
            self.assertEqual(set(target.get("env", {})) - {"REFRACT_DISABLE"}, set())

    def test_default_profile_exists_and_every_target_id_is_used_by_a_profile(self) -> None:
        profile = self.config["daemon"]["default_profile"]
        self.assertIn(profile, self.config["profiles"])
        ids = {t["id"] for t in self.config["targets"]}
        used = {
            i for agents in self.config["profiles"].values() for v in agents.values() for i in v
        }
        self.assertEqual(used, ids)


def _probe_script(name: str, root: Path) -> list[str]:
    """Return a bash command for a probe script. Paths reach the script through variables."""
    text = (_PROBE / name).read_text(encoding="utf-8")
    text = text.replace("/app/answer.txt", '"$T_ANSWER"').replace(
        "/logs/verifier", '"$T_REWARD_DIR"'
    )
    script = root / name.replace("/", "_")
    script.write_text(text, encoding="utf-8")
    return ["bash", str(script)]


@unittest.skipUnless(shutil.which("bash"), "bash is not on PATH")
class ProbeTaskTest(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory(prefix="probe dir ")
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.answer = self.tmp / "answer.txt"
        self.reward = self.tmp / "reward dir" / "reward.txt"
        self.env = {
            **os.environ,
            "T_ANSWER": str(self.answer),
            "T_REWARD_DIR": str(self.reward.parent),
        }

    def _score(self) -> str:
        done = subprocess.run(
            _probe_script("verifier/test.sh", self.tmp), env=self.env, check=False
        )
        self.assertEqual(done.returncode, 0)
        return self.reward.read_text(encoding="utf-8").strip()

    def test_task_has_the_native_layout_and_one_private_fact(self) -> None:
        for path in ("task.md", "environment/Dockerfile", "verifier/test.sh", "oracle/solve.sh"):
            self.assertTrue((_PROBE / path).is_file(), path)
        front = (_PROBE / "task.md").read_text(encoding="utf-8").split("---")[1]
        self.assertIn("private_facts:\n    word: heliotrope", front)
        self.assertIn("model: scripted", front)

    def test_tasks_use_a_denylist_that_admits_the_agent_model_route(self) -> None:
        # BenchFlow 0.10.5 refuses an allowlist for an agent with model_route = "agent".
        tasks = sorted((Path(__file__).resolve().parent / "layer2" / "tasks").glob("*/task.md"))
        self.assertEqual(len(tasks), 3)
        for path in [_PROBE / "task.md", *tasks]:
            front = path.read_text(encoding="utf-8").split("---")[1]
            self.assertIn(
                "environment:\n  cpus: 1\n  memory_mb: 2048\n  network_mode: denylist\n"
                "  blocked_hosts:\n    - pypi.org\n    - files.pythonhosted.org\n",
                front,
                path,
            )
            self.assertNotIn("allowlist", front, path)
            self.assertNotIn("allowed_hosts", front, path)
        self.assertIn(
            "`OwnModelRouteError`",
            (Path(__file__).resolve().parent / "README.md").read_text(encoding="utf-8"),
        )

    def test_prompt_tells_the_agent_to_ask_and_to_write_the_file(self) -> None:
        body = (_PROBE / "task.md").read_text(encoding="utf-8").split("---")[2]
        self.assertIn("Ask the user", body)
        self.assertIn("/app/answer.txt", body)
        self.assertNotIn("heliotrope", body)

    def test_persona_knows_the_word_and_the_prompt_does_not(self) -> None:
        persona = (_PROBE / "prompts" / "user-persona.md").read_text(encoding="utf-8")
        self.assertIn("heliotrope", persona)

    def test_verifier_gives_one_for_the_exact_word_and_zero_otherwise(self) -> None:
        for content, expected in (
            ("heliotrope", "1"),
            ("heliotrope\n", "1"),
            ("heliotrope\n\n", "0"),
            ("heliotrope extra", "0"),
            ("helio trope", "0"),
            ("heli otrope\n", "0"),
            (" heliotrope", "0"),
            ("Heliotrope", "0"),
            ("", "0"),
        ):
            self.answer.write_text(content, encoding="utf-8")
            self.assertEqual(self._score(), expected, repr(content))
        self.answer.unlink()
        self.assertEqual(self._score(), "0")

    def test_verifier_compares_bytes_and_rejects_a_nul_byte(self) -> None:
        for content, expected in (
            (b"helio\x00trope\n", "0"),
            (b"helio\x00trope", "0"),
            (b"heliotrope\x00", "0"),
            (b"heliotrope\n", "1"),
            (b"heliotrope", "1"),
        ):
            self.answer.write_bytes(content)
            self.assertEqual(self._score(), expected, repr(content))

    def test_verifier_exits_nonzero_when_the_reward_cannot_be_written(self) -> None:
        self.answer.write_text("heliotrope\n", encoding="utf-8")
        blocked = self.tmp / "blocked"
        blocked.write_text("a file, not a directory", encoding="utf-8")
        self.env["T_REWARD_DIR"] = str(blocked)
        done = subprocess.run(
            _probe_script("verifier/test.sh", self.tmp),
            env=self.env,
            capture_output=True,
            check=False,
        )
        self.assertNotEqual(done.returncode, 0)

    def test_oracle_writes_the_word_that_the_verifier_accepts(self) -> None:
        subprocess.run(_probe_script("oracle/solve.sh", self.tmp), env=self.env, check=True)
        self.assertEqual(self._score(), "1")


def _image_present() -> bool:
    try:
        code = subprocess.run(
            ["docker", "image", "inspect", run.IMAGE_TAG], capture_output=True, check=False
        ).returncode
    except OSError:
        return False
    return code == 0


_STUB = """#!/bin/sh
echo "PATH=$PATH"
echo "EXECUTOR=$(git -C /app config --local refract.executor || true)"
echo "COMMITS=$(git -C /app rev-list --count HEAD)"
echo "ENABLED=$(python3 -c 'import json,os; print(json.load(open(os.path.expanduser("~/.claude/settings.json")))["enabledPlugins"]["refract@refract"])')"
echo "MODEL=$(python3 -c 'import json,os; print(json.load(open(os.path.expanduser("~/.claude/settings.json"))).get("model"))')"
if command -v refract >/dev/null 2>&1; then echo "REFRACT_ON_PATH=yes"; else echo "REFRACT_ON_PATH=no"; fi
if refract status >/dev/null 2>&1; then echo "STATUS=up"; else echo "STATUS=down"; fi
"""
_PROBE_IMAGE = "refract-bench-probe-test"
_PRIVATE_PATHS = (
    "/opt/refract/bench/layer2/probes",
    "/opt/refract/bench/layer2/tasks",
    "/opt/refract/docs",
    "/opt/refract/.git",
    "/opt/refract/.claude",
)


@unittest.skipUnless(_image_present(), "image refract-bench:current is not built")
class ImageContentsTest(unittest.TestCase):
    """The built image holds the allowlisted files and no private task material."""

    def _sh(self, script: str) -> str:
        cmd = ["docker", "run", "--rm", run.IMAGE_TAG, "sh", "-c", script]
        done = subprocess.run(cmd, capture_output=True, text=True, check=True, timeout=120)
        return done.stdout

    def test_private_paths_do_not_exist_in_the_image(self) -> None:
        script = (
            "for p in " + " ".join(_PRIVATE_PATHS) + '; do [ -e "$p" ] && echo "$p"; done; true'
        )
        self.assertEqual(self._sh(script).split(), [])

    def test_allowlisted_files_exist_in_the_image(self) -> None:
        script = (
            "for p in /opt/refract/plugin /opt/refract/server/pyproject.toml "
            "/opt/refract/.claude-plugin/marketplace.json "
            "/opt/refract/bench/layer2/config/config.toml /opt/refract-bench/arm-launch.sh; "
            'do [ -e "$p" ] || echo "$p"; done; true'
        )
        self.assertEqual(self._sh(script).split(), [])


_T7 = Path(__file__).resolve().parent / "layer2" / "tasks" / "t7-tags-feature"


class T7VerifierTest(unittest.TestCase):
    """Runs the hidden T7 checks on local copies of the seed. No Docker and no model."""

    def _score(self, *edits: tuple[str, str, str], oracle: bool = True) -> str:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            shutil.copytree(_T7 / "environment" / "seed", repo)
            if oracle:
                shutil.copytree(_T7 / "oracle" / "files", repo, dirs_exist_ok=True)
            for path, old, new in edits:
                text = (repo / path).read_text(encoding="utf-8")
                self.assertIn(old, text)
                (repo / path).write_text(text.replace(old, new), encoding="utf-8")
            check = [sys.executable, "-B", "-I", str(_T7 / "verifier" / "check.py")]
            done = subprocess.run(
                [*check, str(repo), str(_T7 / "verifier" / "seed_tests")],
                capture_output=True,
                text=True,
                check=True,
                timeout=600,
            )
        return done.stdout.splitlines()[-1]

    def test_the_unchanged_seed_scores_zero(self) -> None:
        self.assertEqual(self._score(oracle=False), "0.0")

    def test_the_oracle_scores_one(self) -> None:
        self.assertEqual(self._score(), "1.0")

    def test_a_tag_change_that_leaves_the_index_stale_scores_one_half(self) -> None:
        stale = (
            "notes/cli.py",
            '    index.remove_note(current, note["id"])\n    index.add_note(current, note)\n',
            "",
        )
        self.assertEqual(self._score(stale), "0.5")

    def test_rewriting_untouched_note_files_scores_three_quarters(self) -> None:
        rewrite = (
            "notes/cli.py",
            "    for note in store.all_notes():\n        if wanted is None",
            "    for note in store.all_notes():\n        store.save(note)\n        if wanted is None",
        )
        self.assertEqual(self._score(rewrite), "0.75")

    def test_the_verifier_copy_of_the_seed_tests_matches_the_seed(self) -> None:
        seed = _T7 / "environment" / "seed" / "tests"
        copy = _T7 / "verifier" / "seed_tests"
        names = sorted(p.name for p in seed.iterdir() if p.is_file())
        self.assertEqual(names, sorted(p.name for p in copy.iterdir() if p.is_file()))
        for name in names:
            self.assertEqual((seed / name).read_bytes(), (copy / name).read_bytes(), name)


@unittest.skipUnless(_image_present(), "image refract-bench:current is not built")
class ArmLaunchInImageTest(unittest.TestCase):
    """Runs arm-launch.sh in the probe image workspace with a stub for claude-agent-acp. No model call."""

    @classmethod
    def setUpClass(cls) -> None:
        context = str(_PROBE / "environment")
        subprocess.run(
            ["docker", "build", "-q", "-t", _PROBE_IMAGE, context],
            capture_output=True,
            check=True,
            timeout=600,
        )

    def _launch(self, arm: str, *command: str) -> dict[str, str]:
        with tempfile.TemporaryDirectory() as tmp:
            stub = Path(tmp) / "claude-agent-acp"
            stub.write_text(_STUB, encoding="utf-8")
            stub.chmod(0o755)
            script = (
                f"mkdir -p $HOME && PATH=/stub:$PATH exec /opt/refract-bench/arm-launch.sh {arm}"
            )
            script += "".join(f" {shlex.quote(part)}" for part in command)
            cmd = ["docker", "run", "--rm", "-u", "node", "-e", "HOME=/tmp/home"]
            cmd += ["-v", f"{tmp}:/stub:ro", _PROBE_IMAGE, "sh", "-c", script]
            proc = subprocess.run(cmd, capture_output=True, text=True, check=False, timeout=300)
        self.assertEqual(proc.returncode, 0, proc.stderr[-500:])
        return dict(line.split("=", 1) for line in proc.stdout.splitlines() if "=" in line)

    def test_every_arm_pins_sonnet(self) -> None:
        for arm in run.ARMS:
            with self.subTest(arm=arm):
                self.assertEqual(self._launch(arm)["MODEL"], "sonnet")

    def test_a_command_after_the_arm_runs_in_place_of_the_adapter(self) -> None:
        seen = self._launch("arm-b-inline", "sh", "-c", "echo ADAPTER=skipped")
        self.assertEqual((seen["ADAPTER"], "ENABLED" in seen), ("skipped", False))

    def test_probe_workspace_is_a_git_repository_with_one_commit(self) -> None:
        self.assertEqual(self._launch("arm-b-inline")["COMMITS"], "1")

    def test_arm_a_disables_the_plugin_and_keeps_refract_off_path(self) -> None:
        seen = self._launch("arm-a-plain")
        self.assertEqual(
            (seen["ENABLED"], seen["EXECUTOR"], seen["REFRACT_ON_PATH"], seen["STATUS"]),
            ("False", "", "no", "down"),
        )

    def test_arm_b_enables_the_plugin_sets_inline_and_keeps_refract_off_path(self) -> None:
        seen = self._launch("arm-b-inline")
        self.assertEqual(
            (seen["ENABLED"], seen["EXECUTOR"], seen["REFRACT_ON_PATH"], seen["STATUS"]),
            ("True", "inline", "no", "down"),
        )
        self.assertNotIn("/opt/refract-bin", seen["PATH"])

    def test_arm_c_enables_the_plugin_sets_external_and_starts_the_daemon(self) -> None:
        seen = self._launch("arm-c-external")
        self.assertEqual(
            (seen["ENABLED"], seen["EXECUTOR"], seen["REFRACT_ON_PATH"], seen["STATUS"]),
            ("True", "external", "yes", "up"),
        )
        self.assertTrue(seen["PATH"].startswith("/opt/refract-bin:"))


_ORACLE_COMMAND = (
    "bench eval run --tasks-dir bench/layer2/probes/simulated-user --agent oracle "
    "--sandbox docker --jobs-dir bench/results/dev/probe-oracle"
)
_NOOP_COMMAND = (
    "bench eval run --tasks-dir bench/layer2/probes/simulated-user "
    "--agent nop --sandbox docker --jobs-dir bench/results/dev/probe-noop"
)


class ReadmeLayer2Test(unittest.TestCase):
    def setUp(self) -> None:
        self.text = (Path(__file__).resolve().parent / "README.md").read_text(encoding="utf-8")

    def test_readme_records_the_benchflow_version_and_the_exact_commands(self) -> None:
        for text in (
            "benchflow==0.10.5",
            "bench tasks check bench/layer2/probes/simulated-user",
            _ORACLE_COMMAND,
            _NOOP_COMMAND,
            "script: cannot run a --user loop; drop the user/loop strategy",
            "--agent script:bench/layer2/agents/do-nothing.sh",
            "BENCHFLOW_AGENTS_DIR",
            "--trials",
            "--agent-env",
            "python3 bench/run.py layer2",
            "python3 bench/run.py all",
        ):
            self.assertIn(text, self.text)

    def test_readme_explains_the_probe_reward_without_private_task_material(self) -> None:
        self.assertIn("a reward of 1 shows that the simulated user answered", self.text)
        self.assertIn("Phase 6 trajectory", self.text)

    def test_probe_verdict_appears_once(self) -> None:
        for phrase in (
            "shows that the simulated user answered",
            "to tell a lost question from a lost file write",
            "T1 and T5 are dropped only when the trajectory shows",
        ):
            self.assertEqual(self.text.count(phrase), 1, phrase)

    def test_readme_runner_command_matches_the_argv_that_run_layer2_builds(self) -> None:
        argv = run._layer2_cmd("bench", Path("TASKS"), "TASK", "ARM", Path("JOBS"))
        documented = " ".join(argv).replace("TASKS", "<dir>").replace("TASK", "<task>")
        documented = documented.replace("ARM", "<arm>").replace("JOBS", "<dir>")
        self.assertIn(f"`{documented}`", self.text)
        self.assertIn("--retry-attempts 0", documented)

    def test_readme_probe_verdict_follows_the_trajectory_rule(self) -> None:
        self.assertNotIn("A reward of 0.0 with a complete trial shows that it did not", self.text)
        self.assertNotIn("Under that result, DESIGN.md drops T1 and T5", self.text)
        self.assertIn("T1 and T5 are dropped only when the trajectory shows", self.text)

    def test_documented_image_command_is_the_runner_subcommand(self) -> None:
        dockerfile = (_IMAGE / "Dockerfile").read_text(encoding="utf-8")
        for text in (self.text, dockerfile):
            self.assertIn("uv run --project server python bench/run.py image", text)
            self.assertNotIn("docker build -t refract-bench:current", text)

    def test_readme_layer1_infra_rule_is_the_rule_of_parse_layer1(self) -> None:
        self.assertIn(
            "A run is an infra trial when its `score` is not a number, its `error` is not `null`, "
            "or `skippedPaidGraders` is `true`.",
            self.text,
        )
        self.assertNotIn("A run with a non-null `error` and no `score`", self.text)

    def test_readme_records_the_live_check_results_exactly(self) -> None:
        self.assertIn("\n## Live check results\n", self.text)
        for phrase in (
            (
                "Item 1, simulated user under the ACP harness: not run. Reason: "
                "`CLAUDE_CODE_OAUTH_TOKEN` from the benchmark account was not set. Next step: the "
                "maintainer runs smoke commands 1 and 2 from the README."
            ),
            (
                "Item 2, Codex login in the sandbox: not applicable. No arm runs Codex. "
                "`codex` stays only for its version in the summary."
            ),
            (
                "Item 4, whether the `claude plugin eval` baseline arm loads the installed "
                "`refract@refract` plugin: not run, same reason."
            ),
            "python3 bench/run.py layer1 --runs 1 --case 'l1-01*' --out bench/results/dev/live-l1",
            "plugin and SessionStart hook loading under the ACP adapter",
            "token delivery to the adapter",
            "whether the arms reach their model host under `network_mode: denylist`",
            "whether a trial needs `--allow-task-processes-with-credentials`",
            "whether the L1-08 fresh-run `input_match` sees `command` as the first Bash input key",
        ):
            self.assertIn(phrase, self.text)

    def test_answer_turn_task_is_the_probe_with_layer2_metadata(self) -> None:
        task = Path(__file__).resolve().parent / "layer2" / "tasks" / "t8-answer-turn"
        for path in ("environment/Dockerfile", "verifier/test.sh", "oracle/solve.sh"):
            self.assertEqual((task / path).read_bytes(), (_PROBE / path).read_bytes(), path)
        persona = "prompts/user-persona.md"
        self.assertEqual((task / persona).read_bytes(), (_PROBE / persona).read_bytes())
        front, body = (task / "task.md").read_text(encoding="utf-8").split("---")[1:3]
        self.assertIn("tags: [t8, harm-check, answer-turn]", front)
        self.assertEqual(body, (_PROBE / "task.md").read_text(encoding="utf-8").split("---")[2])

    def test_readme_defers_t1_and_t5_and_the_task_directories_do_not_exist(self) -> None:
        self.assertIn("T1 and T5 are deferred, not dropped.", self.text)
        self.assertIn("`1/1 passed` under `arm-b-inline`", self.text)
        tasks = Path(__file__).resolve().parent / "layer2" / "tasks"
        self.assertFalse((tasks / "t1-csv-requirements").exists())
        self.assertFalse((tasks / "t5-user-changes").exists())

    def test_readme_states_the_lint_scope(self) -> None:
        self.assertIn(
            "The runner lint covers `bench/` without `bench/layer2/tasks/`, which holds task "
            "content, not runner code. Run `ruff check` and `ruff format --check` with "
            "`--extend-exclude bench/layer2/tasks`.",
            self.text,
        )

    def test_baseline_copy_takes_the_selected_reviewed_summary(self) -> None:
        self.assertIn("summary=bench/results/calibration/run-1/summary.json", self.text)
        self.assertIn("set this to the reviewed file, run-1 or run-2", self.text)
        self.assertNotIn("cp bench/results/calibration/run-1/summary.json", self.text)

    def test_item_4_needs_a_successful_refract_skill_result_in_the_without_trace(self) -> None:
        for phrase in (
            "python3 bench/run.py layer1 --runs 1 --case 'l1-01*' --out bench/results/dev/live-l1",
            "a successful `Skill` tool result for a `refract:` skill",
            "inconclusive",
            "https://code.claude.com/docs/en/plugin-evals#how-runs-are-isolated",
            (
                "Each run gets a temporary home directory, working directory, and Claude Code "
                "configuration, and the agent under test runs there as a `claude -p` child "
                "process with only your plugin loaded."
            ),
            (
                "Personal: your user settings file, hooks, `CLAUDE.md` files, MCP servers, other "
                "installed plugins, memory, and skills are absent."
            ),
        ):
            self.assertIn(phrase, self.text)
        self.assertNotIn(
            "If a `without` trace shows a `Skill` call for a `refract` skill", self.text
        )

    def test_readme_has_the_calibration_procedure(self) -> None:
        self.assertIn("\n## Calibration and first baseline\n", self.text)
        for phrase in (
            "two full runs at an unchanged SHA",
            "python3 bench/run.py all --out bench/results/calibration/run-1",
            "python3 bench/run.py all --out bench/results/calibration/run-2",
            "git rev-parse HEAD",
            "git status --porcelain",
            "`UNIT_DROP`",
            "`AGGREGATE_DROP`",
            "`MAX_INFRA`",
            "version=$(head -1 README.md | sed 's/^# Refract //')",
            'cp "$summary" "bench/baselines/$version.json"',
            "file name order",
        ):
            self.assertIn(phrase, self.text)

    def _calibration(self, first: list[Trial], second: list[Trial]) -> str:
        block = self.text.split("<<'PY'\n", 1)[1].split("\nPY\n", 1)[0]
        with tempfile.TemporaryDirectory() as tmp:
            paths = []
            for index, trials in enumerate((first, second)):
                path = Path(tmp) / f"s{index}.json"
                path.write_text(json.dumps(run.summarize(trials, "sha", {})), encoding="utf-8")
                paths.append(str(path))
            proc = _REAL_RUN(
                ["python3", "-", *paths], input=block, capture_output=True, text=True, check=False
            )
        self.assertEqual(proc.returncode, 0, proc.stderr)
        return proc.stdout

    @staticmethod
    def _cells(reward: float) -> list[Trial]:
        return [
            _t("t2", "arm-a-plain", reward),
            _t("t2", "arm-b-inline", reward),
            Trial("layer1", "c1", "with", reward, False),
            Trial("layer1", "c1", "without", 0.0, False),
        ]

    def test_calibration_spread_command_prints_the_spread_of_two_summaries(self) -> None:
        out = self._calibration(self._cells(1.0), self._cells(0.5))
        self.assertIn("sha equal: True", out)
        self.assertIn("layer1 c1 with 1.0 0.5 spread 0.5", out)
        self.assertIn("layer2 t2 arm-b-inline 1.0 0.5 spread 0.5", out)

    def test_calibration_compares_the_union_of_cells_and_flags_gaps(self) -> None:
        second = [t for t in self._cells(1.0) if t.arm != "arm-b-inline"]
        second.append(_t("t9", "arm-a-plain", 1.0))
        out = self._calibration(self._cells(1.0), second)
        self.assertIn("layer2 t2 arm-b-inline 1.0 - MISSING in run 2", out)
        self.assertIn("layer2 t9 arm-a-plain - 1.0 MISSING in run 1", out)

    def test_calibration_flags_an_unscored_cell(self) -> None:
        second = self._cells(1.0)
        second[0] = _t("t2", "arm-a-plain", None, infra=True)
        out = self._calibration(self._cells(1.0), second)
        self.assertIn("layer2 t2 arm-a-plain 1.0 None UNSCORED", out)

    def test_calibration_flags_a_cell_over_max_infra_before_its_spread_line(self) -> None:
        second = self._cells(1.0) + [_t("t2", "arm-a-plain", None, infra=True)] * 2
        second += [Trial("layer1", "c1", "with", None, True)]
        out = self._calibration(self._cells(1.0), second)
        flag = "OVER MAX_INFRA: layer2 t2 arm-a-plain run 2 infra 2"
        self.assertIn(flag, out)
        self.assertLess(out.index(flag), out.index("layer2 t2 arm-a-plain 1.0 1.0 spread 0.0"))
        self.assertNotIn("run 1 infra", out)
        self.assertNotIn("OVER MAX_INFRA: layer1", out)

    def test_calibration_script_uses_the_max_infra_of_the_runner(self) -> None:
        self.assertIn(f"MAX_INFRA = {run.MAX_INFRA}", self.text)

    def test_calibration_prints_the_infra_count_of_each_run_for_each_layer(self) -> None:
        second = self._cells(1.0) + [
            _t("t2", "arm-a-plain", None, infra=True),
            Trial("layer1", "c1", "with", None, True),
        ]
        out = self._calibration(self._cells(1.0), second)
        self.assertIn("infra run 1: layer1 0, layer2 0", out)
        self.assertIn("infra run 2: layer1 1, layer2 1", out)
        self.assertLess(out.index("infra run 1"), out.index("spread"))

    def test_readme_does_not_state_a_manifest_description_exception(self) -> None:
        self.assertNotIn("name, description, and the arm argument", self.text)

    def test_readme_answers_the_max_cost_question_with_its_source(self) -> None:
        self.assertIn("not on plan usage", self.text)
        self.assertIn("https://code.claude.com/docs/en/plugin-evals", self.text)


if __name__ == "__main__":
    unittest.main()
