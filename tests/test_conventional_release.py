#!/usr/bin/env python3
"""Unit and integration tests for scripts/ci/conventional_release.py."""

from __future__ import annotations

import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


SCRIPT_PATH = Path(__file__).resolve().parents[1] / "scripts" / "ci" / "conventional_release.py"


def _load_module():
    spec = importlib.util.spec_from_file_location("conventional_release", SCRIPT_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


CR = _load_module()


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=str(repo),
        text=True,
        capture_output=True,
        check=True,
        timeout=30,
    )
    return proc.stdout.strip()


def _init_repo(tmp: Path, remote_url: str = "https://github.com/example/sample.git") -> Path:
    repo = tmp / "repo"
    repo.mkdir()
    _git(repo, "init", "-b", "main")
    _git(repo, "config", "user.name", "Test User")
    _git(repo, "config", "user.email", "test@example.com")
    _git(repo, "remote", "add", "origin", remote_url)
    return repo


def _commit(repo: Path, subject: str, body: str = "", filename: str = "file.txt") -> str:
    target = repo / filename
    prev = target.read_text(encoding="utf-8") if target.exists() else ""
    target.write_text(prev + subject + "\n", encoding="utf-8")
    _git(repo, "add", filename)
    cmd = ["commit", "-m", subject]
    if body:
        cmd.extend(["-m", body])
    _git(repo, *cmd)
    return _git(repo, "rev-parse", "HEAD")


class TitleValidationTests(unittest.TestCase):
    def test_valid_conventional_titles(self) -> None:
        valid = [
            "feat: add release workflow",
            "fix(ci): handle empty tag list",
            "perf(engine/vm): trim allocations",
            "refactor(a.b_c/d,e-f): unify helpers",
            "docs!: drop legacy guide",
            "chore(deps)!: upgrade runtime",
            "test: cover breaking change body",
            "build: update script flags",
            "revert: undo broken commit",
            "style: format headers",
            "ci: abc",
            'Revert "feat(ci): add release workflow"',
        ]
        for title in valid:
            with self.subTest(title=title):
                ok, _ = CR.validate_pr_title(title)
                self.assertTrue(ok, f"Expected valid title: {title!r}")

    def test_invalid_conventional_titles(self) -> None:
        invalid = [
            "",
            "   ",
            "add release workflow",
            "wip: experiment",
            "feat:no space after colon",
            "feat: ab",
            "feat:   ",
            "feat:   abc",
            "feat: a  ",
            "feat(): empty scope",
            "feat(-bad): leading dash in scope",
            "feat(bad scope): space in scope",
            'Revert ""',
            "feat: line one\nline two",
        ]
        for title in invalid:
            with self.subTest(title=title):
                ok, _ = CR.validate_pr_title(title)
                self.assertFalse(ok, f"Expected invalid title: {title!r}")

    def test_cli_check_title_reads_github_event_path(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            event_file = Path(td) / "event.json"
            event_file.write_text(
                json.dumps({"pull_request": {"title": "fix(cli): validate event json"}}),
                encoding="utf-8",
            )
            env = {k: v for k, v in os.environ.items() if k != "GITHUB_EVENT_PATH"}
            env["GITHUB_EVENT_PATH"] = str(event_file)
            proc = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "check-title"],
                env=env,
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)

            event_file.write_text(
                json.dumps({"pull_request": {"title": "bad title"}}),
                encoding="utf-8",
            )
            proc_bad = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "check-title"],
                env=env,
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc_bad.returncode, 1)


class SemverAndChangelogTests(unittest.TestCase):
    def test_initial_release_and_semver_bumps(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "fix(core): patch null deref")
            plan_patch = CR.plan_release(repo, "auto", 100)
            self.assertFalse(plan_patch.skipped)
            self.assertEqual(plan_patch.prev_tag, "v0.0.0")
            self.assertEqual(plan_patch.new_tag, "v0.0.1")
            self.assertEqual(plan_patch.bump, "patch")

            _commit(repo, "feat(api): add status endpoint")
            plan_minor = CR.plan_release(repo, "auto", 100)
            self.assertEqual(plan_minor.new_tag, "v0.1.0")
            self.assertEqual(plan_minor.bump, "minor")
            self.assertIn("| `api` | 1 | feat |", plan_minor.notes)
            self.assertIn("| `core` | 1 | fix |", plan_minor.notes)
            self.assertIn("https://github.com/example/sample/commits/v0.1.0", plan_minor.notes)

            _git(repo, "tag", "-a", "v0.1.0", "-m", "Release v0.1.0")
            _commit(repo, "docs(readme): clarify setup")
            plan_after_tag = CR.plan_release(repo, "auto", 100)
            self.assertEqual(plan_after_tag.prev_tag, "v0.1.0")
            self.assertEqual(plan_after_tag.new_tag, "v0.1.1")
            self.assertEqual(len(plan_after_tag.commits), 1)
            self.assertIn(
                "https://github.com/example/sample/compare/v0.1.0...v0.1.1",
                plan_after_tag.notes,
            )

            plan_forced_minor = CR.plan_release(repo, "minor", 100)
            self.assertEqual(plan_forced_minor.new_tag, "v0.2.0")
            plan_forced_major = CR.plan_release(repo, "major", 100)
            self.assertEqual(plan_forced_major.new_tag, "v1.0.0")

    def test_semver_tag_sort_numeric_and_merged_only(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat: first")
            _git(repo, "tag", "-a", "v0.9.0", "-m", "v0.9.0")
            _commit(repo, "feat: second")
            _git(repo, "tag", "-a", "v0.10.0", "-m", "v0.10.0")
            _git(repo, "checkout", "-b", "side")
            _commit(repo, "feat: unmerged side commit", filename="side.txt")
            _git(repo, "tag", "-a", "v9.0.0", "-m", "unmerged")
            _git(repo, "checkout", "main")
            _commit(repo, "fix: main hotfix")

            plan = CR.plan_release(repo, "auto", 100)
            self.assertEqual(plan.prev_tag, "v0.10.0")
            self.assertEqual(plan.new_tag, "v0.10.1")

    def test_breaking_bang_and_body_always_force_major(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat: base")
            _git(repo, "tag", "-a", "v1.2.3", "-m", "v1.2.3")
            _commit(repo, "fix(auth)!: change token format")

            for mode in ("auto", "patch", "minor", "major"):
                plan = CR.plan_release(repo, mode, 100)
                self.assertTrue(plan.has_breaking)
                self.assertEqual(plan.bump, "major")
                self.assertEqual(plan.new_tag, "v2.0.0")

        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat: base")
            _git(repo, "tag", "-a", "v0.4.2", "-m", "v0.4.2")
            _commit(
                repo,
                "refactor(cli): simplify flags",
                body="Some context.\n\nBREAKING-CHANGE: removed --legacy",
            )
            plan = CR.plan_release(repo, "patch", 100)
            self.assertTrue(plan.has_breaking)
            self.assertEqual(plan.bump, "major")
            self.assertEqual(plan.new_tag, "v1.0.0")
            self.assertIn("Breaking Changes", plan.notes)
            self.assertIn("removed --legacy", plan.notes)

    def test_zero_commits_since_tag_skips_cleanly(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat: init")
            _git(repo, "tag", "-a", "v1.0.0", "-m", "v1.0.0")

            proc = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "release", "--repo", str(repo)],
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("skipping release", proc.stdout.lower())
            self.assertEqual(_git(repo, "tag", "-l"), "v1.0.0")

    def test_initial_limit_caps_initial_release_notes(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat(old)!: oldest breaking change")
            for idx in range(5):
                _commit(repo, f"fix(mod{idx}): patch item {idx}")

            plan = CR.plan_release(repo, "auto", 3)
            self.assertEqual(len(plan.commits), 6)
            self.assertEqual(plan.new_tag, "v1.0.0")
            self.assertIn("capped to the latest 3 of 6 commits", plan.notes)
            self.assertIn("patch item 4", plan.notes)
            self.assertIn("patch item 2", plan.notes)
            self.assertNotIn("patch item 1", plan.notes)

    def test_dry_run_does_not_create_tags(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat(ci): add workflow")

            proc = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    str(SCRIPT_PATH),
                    "release",
                    "--repo",
                    str(repo),
                    "--dry-run",
                ],
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertIn("[dry-run]", proc.stdout)
            self.assertIn("v0.1.0", proc.stdout)
            self.assertEqual(_git(repo, "tag", "-l"), "")

    def test_notes_capped_at_110000_chars(self) -> None:
        commits = [
            CR.CommitInfo(
                sha=f"{i:040x}",
                short_sha=f"{i:07x}",
                subject=f"fix(scope{i % 5}): {'x' * 500}",
                body="",
                author="tester",
                commit_type="fix",
                scope=f"scope{i % 5}",
                description=f"item {i} " + ("x" * 500),
                is_breaking=False,
                breaking_note=None,
            )
            for i in range(300)
        ]
        notes = CR.build_release_notes(
            prev_tag="v1.0.0",
            has_prev_tag=True,
            new_tag="v1.0.1",
            effective_bump="patch",
            commits=commits,
            initial_limit=100,
            repo_url="https://github.com/example/sample",
        )
        self.assertLessEqual(len(notes), 110_000)
        self.assertIn("Full Changelog", notes)
        self.assertIn("Summary by Scope", notes)


if __name__ == "__main__":
    unittest.main()
