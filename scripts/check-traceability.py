#!/usr/bin/env python3
# SPDX-FileCopyrightText: 2026 Florian Schaal
# SPDX-License-Identifier: BUSL-1.1
# Change Date: one year after this version is published. Change License: Apache-2.0.

"""Checks spec/TRACEABILITY.md against the requirements, the tests and the files of the repository."""

import collections
import pathlib
import re
import sys

root = pathlib.Path(__file__).resolve().parent.parent
states = ("Done", "Partial", "Not started")
problems = []

required = [
    requirement
    for spec in sorted((root / "spec").glob("[0-9]*.md"))
    for requirement in re.findall(r"^#### ([A-Z]+-\d+) ", spec.read_text(), re.M)
]
matrix = (root / "spec/TRACEABILITY.md").read_text()
rows = re.findall(r"^\| ([A-Z]+-\d+) \| .*? \| ([^|]*) \| (.*) \|$", matrix, re.M)
if [row[0] for row in rows] != required:
    listed = collections.Counter(row[0] for row in rows)
    wrong = {i for i in listed.keys() | set(required) if listed[i] != required.count(i)}
    problems.append(f"missing, unknown, repeated or out of order: {sorted(wrong)}")

sources = [path.read_text() for path in (root / "crates").rglob("*.rs")]
tests = set(re.findall(r"\bfn (\w+)", "\n".join(sources)))
for requirement, state, verification in rows:
    if state not in states:
        problems.append(f"{requirement}: unknown state {state!r}")
    for name in re.findall(r"`([^`]+)`", verification):
        if "/" in name and " " not in name:
            if not name.startswith("/") and not (root / name).exists():
                problems.append(f"{requirement}: no file {name}")
        elif re.fullmatch(r"[a-z0-9]+(_[a-z0-9]+){2,}", name) and name not in tests:
            problems.append(f"{requirement}: no test {name}")

counted = collections.Counter(state for _, state, _ in rows)
for state in states:
    if f"| {state} | {counted[state]} |" not in matrix:
        problems.append(f"the summary should say {counted[state]} {state}")

print("\n".join(problems) or f"{len(rows)} requirements: {dict(counted)}")
sys.exit(bool(problems))
