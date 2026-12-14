"""Run the unittest suite of a tree and print one JSON record for each test.

Usage: suite_outcomes.py TREE
Discovers tests with `discover -s tests -t .` and the default pattern in TREE, runs them, and reads
the outcomes from a unittest result object. Each record holds `id`, `outcome` (`ok`, `failure`,
`error`, `load_error`, or `other`), and `bases` (the class names of the exception, if any).
A test method with several subtest failures has one record for each outcome.
"""

import contextlib
import json
import os
import sys
import unittest


class Recorder(unittest.TestResult):
    def __init__(self):
        super().__init__()
        self.records = []

    def record(self, test, outcome, err=None):
        if getattr(test, "test_case", None) is not None:
            test = test.test_case
        if test.__class__.__name__ == "_FailedTest":
            outcome = "load_error"
        bases = [c.__name__ for c in err[0].__mro__] if err else []
        self.records.append({"id": test.id(), "outcome": outcome, "bases": bases})

    def addSuccess(self, test):
        self.record(test, "ok")

    def addFailure(self, test, err):
        self.record(test, "failure", err)

    def addError(self, test, err):
        self.record(test, "error", err)

    def addSkip(self, test, reason):
        self.record(test, "other")

    def addExpectedFailure(self, test, err):
        self.record(test, "other")

    def addUnexpectedSuccess(self, test):
        self.record(test, "other")

    def addSubTest(self, test, subtest, err):
        if err is not None:
            self.record(subtest, "failure" if issubclass(err[0], test.failureException) else "error", err)


def main(tree):
    os.chdir(tree)
    sys.path.insert(0, tree)
    result = Recorder()
    with contextlib.redirect_stdout(sys.stderr):
        unittest.TestLoader().discover("tests", top_level_dir=".").run(result)
    json.dump(sorted(result.records, key=lambda r: r["id"]), sys.stdout)
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: suite_outcomes.py TREE")
    sys.exit(main(os.path.abspath(sys.argv[1])))
