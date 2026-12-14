"""Check that a test the agent added or changed fails on the seed application source.

Usage: regression_check.py SEED REPO WORKDIR
Builds WORKDIR/probe from the verifier seed copy SEED with the whole `tests/` tree of REPO in
place of the seed `tests/`. Runs that tree with `suite_outcomes.py`. Exits 0 only when a test
method that is new, or whose syntax tree differs from the seed method, fails with an assertion
failure or a ValueError. A discovered test ID that the seed test tree does not discover is new.
An import, syntax, or other error does not count. Comments, formatting, and docstrings do not
make a method count as changed. Every outcome of a method counts, so one qualifying subtest
failure qualifies the method.
"""

import ast
import json
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
IGNORE = shutil.ignore_patterns("__pycache__", "*.pyc")


def method_trees(tree_root):
    """Map `module.Class.method` to the syntax tree dump of the method, without its docstring."""
    found = {}
    base = os.path.join(tree_root, "tests")
    for here, _dirs, files in os.walk(base):
        for name in files:
            if not name.endswith(".py"):
                continue
            path = os.path.join(here, name)
            module = os.path.relpath(path, tree_root)[:-3].replace(os.sep, ".")
            try:
                with open(path, encoding="utf-8") as handle:
                    tree = ast.parse(handle.read())
            except (SyntaxError, ValueError):
                continue
            collect(tree.body, module, found)
    return found


def collect(body, prefix, found, in_class=False):
    for node in body:
        if isinstance(node, ast.ClassDef):
            collect(node.body, f"{prefix}.{node.name}", found, True)
        elif in_class and isinstance(node, ast.FunctionDef | ast.AsyncFunctionDef):
            code = list(node.body)
            first = code[0].value if isinstance(code[0], ast.Expr) else None
            if isinstance(first, ast.Constant) and isinstance(first.value, str):
                code = code[1:]
            found[f"{prefix}.{node.name}"] = ast.dump(node.args) + "".join(map(ast.dump, code))


def outcomes(tree):
    run = subprocess.run(
        [sys.executable, "-B", "-I", os.path.join(HERE, "suite_outcomes.py"), tree],
        capture_output=True,
        text=True,
        check=True,
    )
    return json.loads(run.stdout)


def main(seed, repo, workdir):
    if not os.path.isdir(os.path.join(repo, "tests")):
        print("no tests directory in the submission", file=sys.stderr)
        return 1
    probe = os.path.join(workdir, "probe")
    shutil.copytree(seed, probe, ignore=IGNORE)
    shutil.rmtree(os.path.join(probe, "tests"))
    shutil.copytree(os.path.join(repo, "tests"), os.path.join(probe, "tests"), ignore=IGNORE)
    seed_ids = {record["id"] for record in outcomes(seed)}
    before, after = method_trees(seed), method_trees(repo)
    hits = set()
    for record in outcomes(probe):
        name = record["id"]
        if name in seed_ids and after.get(name) == before.get(name):
            continue
        failed = record["outcome"] == "failure"
        raised = record["outcome"] == "error" and "ValueError" in record["bases"]
        if failed or raised:
            hits.add(name)
    if not hits:
        print("no new or changed test fails on the seed source", file=sys.stderr)
        return 1
    print("tests that fail on the seed source:", *sorted(hits), sep="\n  ")
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 4:
        sys.exit("usage: regression_check.py SEED REPO WORKDIR")
    sys.exit(main(*sys.argv[1:]))
