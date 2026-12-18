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


def _test_env(extra: dict[str, str] | None = None) -> dict[str, str]:
    env = {
        k: v
        for k, v in os.environ.items()
        if k not in ("GITHUB_EVENT_PATH", "GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM")
    }
    env["GIT_CONFIG_GLOBAL"] = "/dev/null"
    env["GIT_CONFIG_NOSYSTEM"] = "1"
    env["GIT_TERMINAL_PROMPT"] = "0"
    if extra:
        env.update(extra)
    return env


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=str(repo),
        env=_test_env(),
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


def _init_repo_with_bare_remote(tmp: Path) -> tuple[Path, Path]:
    bare = tmp / "remote.git"
    bare.mkdir()
    _git(bare, "init", "--bare", "-b", "main")
    repo = _init_repo(tmp, remote_url=str(bare))
    return repo, bare


def _write_stub_gh(tmp: Path) -> tuple[Path, Path, Path, Path]:
    bin_dir = tmp / "bin"
    bin_dir.mkdir()
    state_file = tmp / "gh_releases.json"
    state_file.write_text(json.dumps({}), encoding="utf-8")
    log_file = tmp / "gh_calls.log"
    mode_file = tmp / "gh_mode.txt"
    mode_file.write_text("ok", encoding="utf-8")

    gh_script = bin_dir / "gh"
    gh_script.write_text(
        f"""#!{sys.executable} -I
import json
import pathlib
import sys

STATE = pathlib.Path({str(state_file)!r})
LOG = pathlib.Path({str(log_file)!r})
MODE = pathlib.Path({str(mode_file)!r})

args = sys.argv[1:]
with LOG.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps(args) + "\\n")

mode = MODE.read_text(encoding="utf-8").strip() if MODE.exists() else "ok"
releases = json.loads(STATE.read_text(encoding="utf-8"))

if args[:2] == ["release", "view"]:
    tag = args[2]
    if mode == "view_503":
        sys.stderr.write("HTTP 503: service unavailable\\n")
        sys.exit(1)
    if tag in releases:
        sys.stdout.write(json.dumps(releases[tag]) + "\\n")
        sys.exit(0)
    sys.stderr.write("release not found\\n")
    sys.exit(1)

if args[:2] == ["release", "create"]:
    if mode == "fail_create":
        sys.stderr.write("simulated GitHub API 500\\n")
        sys.exit(1)
    tag = args[2]
    notes_path = None
    title = tag
    idx = 3
    while idx < len(args):
        if args[idx] == "--notes-file" and idx + 1 < len(args):
            notes_path = pathlib.Path(args[idx + 1])
            idx += 2
        elif args[idx] == "--title" and idx + 1 < len(args):
            title = args[idx + 1]
            idx += 2
        else:
            idx += 1
    notes = notes_path.read_text(encoding="utf-8") if notes_path else ""
    releases[tag] = {{"title": title, "notes": notes}}
    STATE.write_text(json.dumps(releases), encoding="utf-8")
    sys.stdout.write(f"https://example.invalid/releases/tag/{{tag}}\\n")
    sys.exit(0)

sys.stderr.write(f"unexpected gh args: {{args!r}}\\n")
sys.exit(2)
""",
        encoding="utf-8",
    )
    gh_script.chmod(0o755)
    return bin_dir, state_file, log_file, mode_file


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
            repo, _ = _init_repo_with_bare_remote(Path(td))
            _commit(repo, "feat: init")
            _git(repo, "tag", "-a", "v1.0.0", "-m", "v1.0.0")

            proc = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "release", "--repo", str(repo)],
                env=_test_env(),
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
                env=_test_env(),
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
        self.assertLessEqual(len(notes.encode("utf-8")), 110_000)
        self.assertIn("Full Changelog", notes)
        self.assertIn("Summary by Scope", notes)

    def test_check_title_missing_event_and_non_object_json(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            missing = Path(td) / "missing.json"
            proc_missing = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "check-title"],
                env=_test_env({"GITHUB_EVENT_PATH": str(missing)}),
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc_missing.returncode, 1)
            self.assertIn("does not exist", proc_missing.stderr)

            array_file = Path(td) / "array.json"
            array_file.write_text("[]", encoding="utf-8")
            proc_array = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "check-title"],
                env=_test_env({"GITHUB_EVENT_PATH": str(array_file)}),
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc_array.returncode, 1)
            self.assertIn("JSON object", proc_array.stderr)
            self.assertNotIn("Traceback", proc_array.stderr)

    def test_plan_json_and_invalid_initial_limit(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat(ci): add json plan")

            proc = subprocess.run(
                [
                    sys.executable,
                    "-I",
                    str(SCRIPT_PATH),
                    "plan",
                    "--repo",
                    str(repo),
                    "--json",
                ],
                env=_test_env(),
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            payload = json.loads(proc.stdout)
            self.assertFalse(payload["skipped"])
            self.assertEqual(payload["new_tag"], "v0.1.0")
            self.assertEqual(payload["bump"], "minor")
            self.assertEqual(payload["commit_count"], 1)

            for bad_limit in ("0", "-5"):
                proc_bad = subprocess.run(
                    [
                        sys.executable,
                        "-I",
                        str(SCRIPT_PATH),
                        "plan",
                        "--repo",
                        str(repo),
                        "--initial-limit",
                        bad_limit,
                    ],
                    env=_test_env(),
                    text=True,
                    capture_output=True,
                    timeout=30,
                )
                self.assertEqual(proc_bad.returncode, 2)
                self.assertIn("--initial-limit", proc_bad.stderr)

    def test_url_normalization_variants(self) -> None:
        cases = {
            "git@github.com:owner/repo.git": "https://github.com/owner/repo",
            "git@github.com:owner/repo": "https://github.com/owner/repo",
            "ssh://git@github.com/owner/repo.git": "https://github.com/owner/repo",
            "ssh://git@github.com:22/owner/repo.git": "https://github.com/owner/repo",
            "ssh://git@gitlab.example.com:2222/group/sub.git": "https://gitlab.example.com/group/sub",
            "https://x-access-token:ghs_secret@github.com/owner/repo.git": "https://github.com/owner/repo",
            "https://github.com/owner/repo/": "https://github.com/owner/repo",
        }
        for raw, expected in cases.items():
            with self.subTest(raw=raw):
                self.assertEqual(CR._normalize_repo_url(raw), expected)

    def test_breaking_body_paragraphs_placeholders_and_subjects(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat: base")
            _git(repo, "tag", "-a", "v1.0.0", "-m", "v1.0.0")

            # Earlier paragraph breaking marker, empty, and placeholder values must NOT trigger major.
            _commit(
                repo,
                "fix(parser): ignore non-footer markers",
                body="BREAKING CHANGE: mentioned in body\n\nNormal trailing paragraph.",
            )
            _commit(
                repo,
                "fix(parser): ignore none placeholder",
                body="Details.\n\nBREAKING CHANGE: none",
            )
            _commit(
                repo,
                "fix(parser): ignore empty marker",
                body="Details.\n\nBREAKING CHANGE:   ",
            )
            _commit(repo, 'Revert "feat!: noisy revert title"')
            _commit(repo, "unconventional commit message")
            plan_non_breaking = CR.plan_release(repo, "auto", 100)
            self.assertFalse(plan_non_breaking.has_breaking)
            self.assertEqual(plan_non_breaking.bump, "patch")
            self.assertEqual(plan_non_breaking.new_tag, "v1.0.1")
            types_seen = {c.commit_type for c in plan_non_breaking.commits}
            self.assertIn("revert", types_seen)
            self.assertIn("other", types_seen)

            # Space form in last paragraph triggers major.
            _commit(
                repo,
                "refactor(api): update response",
                body="Context paragraph.\n\nBREAKING CHANGE: drop legacy field\r\nSigned-off-by: dev",
            )
            plan_space = CR.plan_release(repo, "auto", 100)
            self.assertTrue(plan_space.has_breaking)
            self.assertEqual(plan_space.bump, "major")
            self.assertEqual(plan_space.new_tag, "v2.0.0")
            self.assertIn("drop legacy field", plan_space.notes)

        # Unlisted type with `!:` (`deps!: drop py3.8`) and missing-space (`feat!:x`) trigger major.
        for subject in ("deps!: drop py3.8", "feat!:x"):
            with tempfile.TemporaryDirectory() as td:
                repo = _init_repo(Path(td))
                _commit(repo, "feat: base")
                _git(repo, "tag", "-a", "v1.0.0", "-m", "v1.0.0")
                _commit(repo, subject)
                plan_bang = CR.plan_release(repo, "auto", 100)
                self.assertTrue(plan_bang.has_breaking)
                self.assertEqual(plan_bang.bump, "major")
                self.assertEqual(plan_bang.new_tag, "v2.0.0")

        # Unit separator (\x1f) inside commit body must not shift author/subject fields.
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat(core): handle control chars", body="line1\x1fline2\x1fline3")
            commits = CR.collect_commits(repo, "v0.0.0", False)
            self.assertEqual(len(commits), 1)
            self.assertEqual(commits[0].author, "Test User")
            self.assertEqual(commits[0].subject, "feat(core): handle control chars")
            self.assertIn("line1\x1fline2\x1fline3", commits[0].body)

    def test_multibyte_utf8_truncation_and_breaking_cap(self) -> None:
        # Total chars stay well below 110_000 while UTF-8 byte length exceeds 110_000.
        commits = [
            CR.CommitInfo(
                sha=f"{i:040x}",
                short_sha=f"{i:07x}",
                subject=f"feat(sc{i % 3})!: breaking item {i}",
                body="",
                author="tester",
                commit_type="feat",
                scope=f"sc{i % 3}",
                description=f"item {i} " + ("🔥" * 300),
                is_breaking=True,
                breaking_note="removed " + ("⚠️" * 40),
            )
            for i in range(80)
        ]
        notes = CR.build_release_notes(
            prev_tag="v1.0.0",
            has_prev_tag=True,
            new_tag="v2.0.0",
            effective_bump="major",
            commits=commits,
            initial_limit=100,
            repo_url="https://github.com/example/sample",
        )
        self.assertLessEqual(len(notes), 110_000)
        self.assertLessEqual(len(notes.encode("utf-8")), 110_000)
        self.assertIn("plus 30 additional breaking changes", notes)
        self.assertIn(CR.TRUNCATION_NOTICE.strip(), notes)
        self.assertIn("Full Changelog", notes)

        # Even if prefix itself exceeds 110_000 UTF-8 bytes, notice and footer survive.
        huge_table_commits = [
            CR.CommitInfo(
                sha=f"{i:040x}",
                short_sha=f"{i:07x}",
                subject=f"fix(scope-{i}-{'🚀' * 20}): msg",
                body="",
                author="tester",
                commit_type="fix",
                scope=f"scope-{i}-{'🚀' * 20}",
                description="msg",
                is_breaking=False,
                breaking_note=None,
            )
            for i in range(1200)
        ]
        fallback_notes = CR.build_release_notes(
            prev_tag="v1.0.0",
            has_prev_tag=True,
            new_tag="v1.0.1",
            effective_bump="patch",
            commits=huge_table_commits,
            initial_limit=2000,
            repo_url="https://github.com/example/sample",
        )
        self.assertLessEqual(len(fallback_notes), 110_000)
        self.assertLessEqual(len(fallback_notes.encode("utf-8")), 110_000)
        self.assertIn(CR.TRUNCATION_NOTICE.strip(), fallback_notes)
        self.assertIn("Full Changelog", fallback_notes)

    def test_unreachable_colliding_tag_rejected(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            repo = _init_repo(Path(td))
            _commit(repo, "feat: base")
            _git(repo, "tag", "-a", "v0.1.0", "-m", "v0.1.0")
            _git(repo, "checkout", "-b", "side")
            _commit(repo, "fix: side work", filename="side.txt")
            _git(repo, "tag", "-a", "v0.1.1", "-m", "unmerged v0.1.1")
            _git(repo, "checkout", "main")
            _commit(repo, "fix: main fix")

            with self.assertRaises(RuntimeError) as ctx:
                CR.plan_release(repo, "auto", 100)
            self.assertIn("v0.1.1", str(ctx.exception))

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
                env=_test_env(),
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 1)
            self.assertIn("v0.1.1", proc.stderr)
            self.assertNotIn("Traceback", proc.stderr)

    def test_push_failure_cleans_local_tag(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            missing_remote = tmp / "does-not-exist.git"
            repo = _init_repo(tmp, remote_url=str(missing_remote))
            _commit(repo, "feat(core): ship feature")

            proc = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "release", "--repo", str(repo)],
                env=_test_env(),
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc.returncode, 1)
            self.assertNotIn("Traceback", proc.stderr)
            self.assertTrue(proc.stderr.strip())
            self.assertEqual(_git(repo, "tag", "-l"), "")

    def test_partial_release_failure_backfills_on_next_run_and_skips_after(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            repo, bare = _init_repo_with_bare_remote(tmp)
            bin_dir, state_file, log_file, mode_file = _write_stub_gh(tmp)
            env = _test_env({"PATH": f"{bin_dir}:{os.environ.get('PATH', '')}"})

            _commit(repo, "feat(core): initial feature")
            _git(repo, "push", "-u", "origin", "main")

            # Phase 1: gh release create fails after git push succeeds.
            mode_file.write_text("fail_create", encoding="utf-8")
            proc_fail = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "release", "--repo", str(repo)],
                env=env,
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc_fail.returncode, 1)
            self.assertIn("simulated GitHub API 500", proc_fail.stderr)
            self.assertEqual(_git(repo, "tag", "-l"), "v0.1.0")
            self.assertIn("refs/tags/v0.1.0", _git(bare, "show-ref", "--tags"))
            self.assertEqual(json.loads(state_file.read_text(encoding="utf-8")), {})

            # Non-404 gh release view failure must fail closed without creating release.
            mode_file.write_text("view_503", encoding="utf-8")
            proc_503 = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "release", "--repo", str(repo)],
                env=env,
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc_503.returncode, 1)
            self.assertIn("503", proc_503.stderr)
            self.assertEqual(json.loads(state_file.read_text(encoding="utf-8")), {})

            # Phase 2: gh recovers -> next release run backfills v0.1.0 and skips new tag.
            mode_file.write_text("ok", encoding="utf-8")
            proc_backfill = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "release", "--repo", str(repo)],
                env=env,
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc_backfill.returncode, 0, proc_backfill.stderr)
            self.assertIn("v0.1.0", proc_backfill.stdout)
            self.assertIn("skipping release", proc_backfill.stdout.lower())
            releases = json.loads(state_file.read_text(encoding="utf-8"))
            self.assertIn("v0.1.0", releases)
            self.assertIn("initial feature", releases["v0.1.0"]["notes"])
            self.assertIn("Bump: **minor**", releases["v0.1.0"]["notes"])

            # Phase 3: subsequent run sees existing release and skips without calling create.
            calls_before = len(log_file.read_text(encoding="utf-8").splitlines())
            proc_skip = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "release", "--repo", str(repo)],
                env=env,
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc_skip.returncode, 0, proc_skip.stderr)
            self.assertIn("skipping release", proc_skip.stdout.lower())
            new_calls = [
                json.loads(line)
                for line in log_file.read_text(encoding="utf-8").splitlines()[calls_before:]
            ]
            self.assertEqual(new_calls, [["release", "view", "v0.1.0"]])

            # Phase 4: earlier tag v0.1.0 exists, v0.1.1 pushed without release, new feat commits v0.2.0.
            _commit(repo, "fix(cli): hotfix")
            _git(repo, "tag", "-a", "v0.1.1", "-m", "Release v0.1.1")
            _git(repo, "push", "origin", "refs/tags/v0.1.1")
            _commit(repo, "feat(api): new endpoint")
            _git(repo, "push", "origin", "main")
            proc_chain = subprocess.run(
                [sys.executable, "-I", str(SCRIPT_PATH), "release", "--repo", str(repo)],
                env=env,
                text=True,
                capture_output=True,
                timeout=30,
            )
            self.assertEqual(proc_chain.returncode, 0, proc_chain.stderr)
            releases = json.loads(state_file.read_text(encoding="utf-8"))
            self.assertIn("v0.1.1", releases)
            self.assertIn("Bump: **patch**", releases["v0.1.1"]["notes"])
            self.assertIn("hotfix", releases["v0.1.1"]["notes"])
            self.assertNotIn("initial feature", releases["v0.1.1"]["notes"])
            self.assertIn("v0.2.0", releases)
            self.assertIn("Bump: **minor**", releases["v0.2.0"]["notes"])
            self.assertIn("new endpoint", releases["v0.2.0"]["notes"])


if __name__ == "__main__":
    unittest.main()
