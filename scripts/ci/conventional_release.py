#!/usr/bin/env python3
"""Conventional Commits PR-title checker and SemVer GitHub Release automation."""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from typing import Iterable


ALLOWED_TYPES = (
    "feat",
    "fix",
    "perf",
    "refactor",
    "docs",
    "ci",
    "chore",
    "test",
    "build",
    "revert",
    "style",
)
ALLOWED_TYPES_PATTERN = "|".join(ALLOWED_TYPES)
SCOPE_PATTERN = r"[a-zA-Z0-9][a-zA-Z0-9._/,-]*"

PR_TITLE_RE = re.compile(
    rf"^(?P<type>{ALLOWED_TYPES_PATTERN})"
    rf"(?:\((?P<scope>{SCOPE_PATTERN})\))?"
    rf"(?P<breaking>!)?:\s(?P<description>\S.*)$"
)
COMMIT_SUBJECT_RE = re.compile(
    rf"^(?P<type>{ALLOWED_TYPES_PATTERN})"
    rf"(?:\((?P<scope>{SCOPE_PATTERN})\))?"
    rf"(?P<breaking>!)?:\s+(?P<description>.+)$"
)
GITHUB_REVERT_RE = re.compile(r'^Revert ".+"$')
SEMVER_TAG_RE = re.compile(r"^v(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")
BREAKING_BODY_RE = re.compile(r"(?m)^BREAKING[ -]CHANGE:\s*(?P<note>.*)$")
ANY_BANG_SUBJECT_RE = re.compile(r"^[a-zA-Z]+(?:\([^)]+\))?!:\s+")

MAX_NOTES_CHARS = 110_000
UNSCOPED_LABEL = "(unscoped)"
TRUNCATION_NOTICE = "\n\n_...release notes truncated to fit GitHub release size limit._\n"


@dataclass(frozen=True)
class CommitInfo:
    sha: str
    short_sha: str
    subject: str
    body: str
    author: str
    commit_type: str
    scope: str | None
    description: str
    is_breaking: bool
    breaking_note: str | None


@dataclass(frozen=True)
class ReleasePlan:
    prev_tag: str
    has_prev_tag: bool
    new_tag: str
    bump: str
    commits: list[CommitInfo]
    has_breaking: bool
    notes: str
    skipped: bool = False


def validate_pr_title(title: str) -> tuple[bool, str]:
    """Validate a PR title against Conventional Commits v1.0.0 or GitHub Revert."""
    if not isinstance(title, str) or not title:
        return False, "PR title is empty."
    if "\n" in title or "\r" in title:
        return False, "PR title must be a single line."
    if GITHUB_REVERT_RE.fullmatch(title):
        return True, "Valid GitHub revert PR title."
    match = PR_TITLE_RE.fullmatch(title)
    if not match:
        return (
            False,
            "PR title must follow Conventional Commits v1.0.0: "
            "<type>[optional (scope)][optional !]: <description> "
            f"(allowed types: {', '.join(ALLOWED_TYPES)}) "
            'or GitHub native Revert "<title>".',
        )
    description = match.group("description").strip()
    if len(description) < 3:
        return False, "PR title description after ': ' must be at least 3 characters."
    return True, "Valid Conventional Commit PR title."


def _read_title_from_event(event_path: str) -> str:
    path = Path(event_path)
    if not path.is_file():
        raise ValueError(f"GITHUB_EVENT_PATH does not exist: {event_path}")
    data = json.loads(path.read_text(encoding="utf-8"))
    pr = data.get("pull_request")
    if not isinstance(pr, dict) or "title" not in pr:
        raise ValueError("GITHUB_EVENT_PATH payload does not contain pull_request.title")
    title = pr["title"]
    if not isinstance(title, str):
        raise ValueError("pull_request.title is not a string")
    return title


def _run_git(
    args: list[str], cwd: Path, check: bool = True, timeout: int = 30
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        ["git", *args],
        cwd=str(cwd),
        text=True,
        capture_output=True,
        check=check,
        timeout=timeout,
    )


def _head_exists(cwd: Path) -> bool:
    proc = _run_git(["rev-parse", "--verify", "HEAD"], cwd, check=False)
    return proc.returncode == 0


def find_latest_tag(cwd: Path) -> tuple[str, tuple[int, int, int], bool]:
    """Return (tag_name, (major, minor, patch), has_prev_tag) for merged vX.Y.Z tags."""
    if not _head_exists(cwd):
        return "v0.0.0", (0, 0, 0), False
    proc = _run_git(["tag", "--merged", "HEAD"], cwd)
    best_tag: str | None = None
    best_ver = (0, 0, 0)
    for raw in proc.stdout.splitlines():
        tag = raw.strip()
        match = SEMVER_TAG_RE.fullmatch(tag)
        if not match:
            continue
        ver = (int(match.group(1)), int(match.group(2)), int(match.group(3)))
        if best_tag is None or ver > best_ver:
            best_tag = tag
            best_ver = ver
    if best_tag is None:
        return "v0.0.0", (0, 0, 0), False
    return best_tag, best_ver, True


def _parse_commit(sha: str, short_sha: str, subject: str, body: str, author: str) -> CommitInfo:
    subject_clean = subject.strip()
    match = COMMIT_SUBJECT_RE.fullmatch(subject_clean)
    if match:
        commit_type = match.group("type")
        scope = match.group("scope")
        breaking_bang = bool(match.group("breaking"))
        description = match.group("description").strip()
    elif GITHUB_REVERT_RE.fullmatch(subject_clean):
        commit_type = "revert"
        scope = None
        breaking_bang = False
        description = subject_clean
    else:
        commit_type = "other"
        scope = None
        breaking_bang = bool(ANY_BANG_SUBJECT_RE.match(subject_clean))
        description = subject_clean

    body_match = BREAKING_BODY_RE.search(body)
    breaking_note = body_match.group("note").strip() if body_match else None
    is_breaking = breaking_bang or (body_match is not None)
    return CommitInfo(
        sha=sha,
        short_sha=short_sha,
        subject=subject_clean,
        body=body,
        author=author.strip(),
        commit_type=commit_type,
        scope=scope,
        description=description,
        is_breaking=is_breaking,
        breaking_note=breaking_note or None,
    )


def collect_commits(cwd: Path, prev_tag: str, has_prev_tag: bool) -> list[CommitInfo]:
    """Collect non-merge commits in prev_tag..HEAD (or HEAD if initial)."""
    if not _head_exists(cwd):
        return []
    rev_range = f"{prev_tag}..HEAD" if has_prev_tag else "HEAD"
    proc = _run_git(
        ["log", "--no-merges", "--format=%x1e%H%x1f%h%x1f%s%x1f%b%x1f%an", rev_range],
        cwd,
    )
    commits: list[CommitInfo] = []
    for record in proc.stdout.split("\x1e"):
        if not record.strip("\n\r"):
            continue
        parts = record.split("\x1f", 4)
        if len(parts) < 5:
            continue
        sha, short_sha, subject, body, author = parts
        commits.append(_parse_commit(sha.strip(), short_sha.strip(), subject, body, author))
    return commits


def compute_next_version(
    current: tuple[int, int, int],
    bump_mode: str,
    commits: Iterable[CommitInfo],
) -> tuple[tuple[int, int, int], str]:
    """Compute next (major, minor, patch) and effective bump kind."""
    commit_list = list(commits)
    has_breaking = any(c.is_breaking for c in commit_list)
    has_feat = any(c.commit_type == "feat" for c in commit_list)

    if has_breaking:
        effective = "major"
    elif bump_mode in ("major", "minor", "patch"):
        effective = bump_mode
    elif bump_mode == "auto":
        effective = "minor" if has_feat else "patch"
    else:
        raise ValueError(f"Unsupported bump mode: {bump_mode}")

    major, minor, patch = current
    if effective == "major":
        return (major + 1, 0, 0), effective
    if effective == "minor":
        return (major, minor + 1, 0), effective
    return (major, minor, patch + 1), effective


def _normalize_repo_url(raw_url: str) -> str | None:
    url = raw_url.strip()
    if not url:
        return None
    ssh_match = re.fullmatch(r"git@([^:]+):(.+?)(?:\.git)?", url)
    if ssh_match:
        return f"https://{ssh_match.group(1)}/{ssh_match.group(2)}"
    https_match = re.fullmatch(r"(https?)://(?:[^/@]+@)?([^/]+)/(.+?)(?:\.git)?", url)
    if https_match:
        return f"{https_match.group(1)}://{https_match.group(2)}/{https_match.group(3)}"
    return None


def resolve_repo_url(cwd: Path) -> str | None:
    proc = _run_git(["remote", "get-url", "origin"], cwd, check=False)
    if proc.returncode == 0:
        normalized = _normalize_repo_url(proc.stdout)
        if normalized:
            return normalized
    repo = os.environ.get("GITHUB_REPOSITORY", "").strip()
    if repo:
        server = os.environ.get("GITHUB_SERVER_URL", "https://github.com").rstrip("/")
        return f"{server}/{repo}"
    return None


def _format_commit_line(commit: CommitInfo) -> str:
    badge = "**[BREAKING]** " if commit.is_breaking else ""
    if commit.commit_type == "other":
        return f"- {badge}{commit.description} (`{commit.short_sha}`)"
    return f"- {badge}**{commit.commit_type}**: {commit.description} (`{commit.short_sha}`)"


def build_release_notes(
    prev_tag: str,
    has_prev_tag: bool,
    new_tag: str,
    effective_bump: str,
    commits: list[CommitInfo],
    initial_limit: int,
    repo_url: str | None,
) -> str:
    """Build scope-grouped Markdown release notes capped at MAX_NOTES_CHARS."""
    if not has_prev_tag and initial_limit > 0 and len(commits) > initial_limit:
        displayed = commits[:initial_limit]
    else:
        displayed = commits

    omitted = len(commits) - len(displayed)
    has_breaking = any(c.is_breaking for c in commits)

    header_lines = [
        f"## Release {new_tag}",
        "",
        (
            f"Bump: **{effective_bump}** | Commits: **{len(commits)}**"
            + (" | **Breaking changes included**" if has_breaking else "")
        ),
    ]
    if omitted > 0:
        header_lines.append(
            f"\n_Initial release notes capped to the latest {len(displayed)} of {len(commits)} commits._"
        )
    header = "\n".join(header_lines)

    breaking_commits = [c for c in commits if c.is_breaking]
    breaking_block = ""
    if breaking_commits:
        b_lines = ["", "### Breaking Changes", ""]
        for c in breaking_commits:
            scope_prefix = f"**{c.scope}**: " if c.scope else ""
            detail = f" — {c.breaking_note}" if c.breaking_note else ""
            b_lines.append(f"- {scope_prefix}{c.description}{detail} (`{c.short_sha}`)")
        breaking_block = "\n".join(b_lines)

    grouped: dict[str, list[CommitInfo]] = {}
    for c in displayed:
        key = c.scope if c.scope else UNSCOPED_LABEL
        grouped.setdefault(key, []).append(c)

    summary_rows = sorted(
        grouped.items(),
        key=lambda item: (-len(item[1]), item[0] == UNSCOPED_LABEL, item[0]),
    )
    table_lines = [
        "",
        "### Summary by Scope",
        "",
        "| Scope | Commits | Types |",
        "| --- | ---: | --- |",
    ]
    for scope_name, items in summary_rows:
        types_str = ", ".join(sorted({c.commit_type for c in items}))
        table_lines.append(f"| `{scope_name}` | {len(items)} | {types_str} |")
    table_block = "\n".join(table_lines)

    section_keys = sorted(grouped.keys(), key=lambda s: (s == UNSCOPED_LABEL, s))
    section_lines = ["", "### Changes by Scope"]
    for scope_name in section_keys:
        section_lines.extend(["", f"#### `{scope_name}`", ""])
        for c in grouped[scope_name]:
            section_lines.append(_format_commit_line(c))
    sections_block = "\n".join(section_lines)

    if repo_url:
        if has_prev_tag:
            compare_target = f"{repo_url}/compare/{prev_tag}...{new_tag}"
        else:
            compare_target = f"{repo_url}/commits/{new_tag}"
    else:
        compare_target = f"`{prev_tag}...{new_tag}`" if has_prev_tag else f"`{new_tag}`"
    footer = f"\n\n**Full Changelog**: {compare_target}\n"

    prefix = f"{header}\n{breaking_block}\n{table_block}".replace("\n\n\n", "\n\n")
    full = f"{prefix}\n{sections_block}{footer}"
    if len(full) <= MAX_NOTES_CHARS:
        return full

    budget = MAX_NOTES_CHARS - len(prefix) - 1 - len(TRUNCATION_NOTICE) - len(footer)
    if budget > 0:
        trimmed = sections_block[:budget]
        if "\n" in trimmed:
            trimmed = trimmed.rsplit("\n", 1)[0]
        candidate = f"{prefix}\n{trimmed}{TRUNCATION_NOTICE}{footer}"
        if len(candidate) <= MAX_NOTES_CHARS:
            return candidate

    fallback = f"{prefix}{TRUNCATION_NOTICE}{footer}"
    return fallback[:MAX_NOTES_CHARS]


def plan_release(cwd: Path, bump_mode: str, initial_limit: int) -> ReleasePlan:
    prev_tag, prev_ver, has_prev_tag = find_latest_tag(cwd)
    commits = collect_commits(cwd, prev_tag, has_prev_tag)
    if not commits:
        return ReleasePlan(
            prev_tag=prev_tag,
            has_prev_tag=has_prev_tag,
            new_tag=prev_tag,
            bump="none",
            commits=[],
            has_breaking=False,
            notes="",
            skipped=True,
        )

    next_ver, effective_bump = compute_next_version(prev_ver, bump_mode, commits)
    new_tag = f"v{next_ver[0]}.{next_ver[1]}.{next_ver[2]}"
    repo_url = resolve_repo_url(cwd)
    notes = build_release_notes(
        prev_tag=prev_tag,
        has_prev_tag=has_prev_tag,
        new_tag=new_tag,
        effective_bump=effective_bump,
        commits=commits,
        initial_limit=initial_limit,
        repo_url=repo_url,
    )
    return ReleasePlan(
        prev_tag=prev_tag,
        has_prev_tag=has_prev_tag,
        new_tag=new_tag,
        bump=effective_bump,
        commits=commits,
        has_breaking=any(c.is_breaking for c in commits),
        notes=notes,
        skipped=False,
    )


def _cmd_check_title(args: argparse.Namespace) -> int:
    if args.title is not None:
        title = args.title
    else:
        event_path = os.environ.get("GITHUB_EVENT_PATH", "").strip()
        if not event_path:
            print(
                "Error: pass --title or set GITHUB_EVENT_PATH with pull_request.title.",
                file=sys.stderr,
            )
            return 1
        try:
            title = _read_title_from_event(event_path)
        except (OSError, ValueError, json.JSONDecodeError) as exc:
            print(f"Error reading PR title from GITHUB_EVENT_PATH: {exc}", file=sys.stderr)
            return 1

    ok, message = validate_pr_title(title)
    stream = sys.stdout if ok else sys.stderr
    print(f"{message} (title={title!r})", file=stream)
    return 0 if ok else 1


def _cmd_plan(args: argparse.Namespace) -> int:
    cwd = Path(args.repo).resolve()
    plan = plan_release(cwd, args.bump, args.initial_limit)
    if args.notes_file and not plan.skipped:
        Path(args.notes_file).write_text(plan.notes, encoding="utf-8")

    if args.json:
        payload = {
            "skipped": plan.skipped,
            "previous_tag": plan.prev_tag,
            "has_previous_tag": plan.has_prev_tag,
            "new_tag": plan.new_tag,
            "bump": plan.bump,
            "commit_count": len(plan.commits),
            "has_breaking": plan.has_breaking,
            "notes": plan.notes,
        }
        print(json.dumps(payload, indent=2))
        return 0

    if plan.skipped:
        print(f"No non-merge commits since {plan.prev_tag}; skipping release.")
        return 0

    print(
        f"Plan: {plan.prev_tag} -> {plan.new_tag} "
        f"(bump={plan.bump}, commits={len(plan.commits)}, breaking={plan.has_breaking})"
    )
    print()
    print(plan.notes, end="")
    return 0


def _cmd_release(args: argparse.Namespace) -> int:
    cwd = Path(args.repo).resolve()
    plan = plan_release(cwd, args.bump, args.initial_limit)
    if plan.skipped:
        print(f"No non-merge commits since {plan.prev_tag}; skipping release.")
        return 0

    print(
        f"Release plan: {plan.prev_tag} -> {plan.new_tag} "
        f"(bump={plan.bump}, commits={len(plan.commits)}, breaking={plan.has_breaking})"
    )

    if args.dry_run:
        print(f"[dry-run] Would create annotated tag: {plan.new_tag}")
        print(f"[dry-run] Would push ref: refs/tags/{plan.new_tag}")
        print(
            f"[dry-run] Would run: gh release create {plan.new_tag} "
            f'--title "{plan.new_tag}" --notes-file <notes.md> --verify-tag'
        )
        print()
        print(plan.notes, end="")
        return 0

    existing = _run_git(["rev-parse", "-q", "--verify", f"refs/tags/{plan.new_tag}"], cwd, check=False)
    if existing.returncode == 0:
        print(f"Error: tag {plan.new_tag} already exists locally.", file=sys.stderr)
        return 1

    notes_path: Path | None = None
    try:
        with tempfile.NamedTemporaryFile(
            mode="w",
            encoding="utf-8",
            suffix=".md",
            prefix=f"release-{plan.new_tag}-",
            delete=False,
        ) as tmp:
            tmp.write(plan.notes)
            notes_path = Path(tmp.name)

        _run_git(["tag", "-a", plan.new_tag, "-m", f"Release {plan.new_tag}", "HEAD"], cwd)
        _run_git(["push", "origin", f"refs/tags/{plan.new_tag}"], cwd, timeout=120)
        subprocess.run(
            [
                "gh",
                "release",
                "create",
                plan.new_tag,
                "--title",
                plan.new_tag,
                "--notes-file",
                str(notes_path),
                "--verify-tag",
            ],
            cwd=str(cwd),
            check=True,
            timeout=120,
        )
    finally:
        if notes_path is not None and notes_path.exists():
            notes_path.unlink()

    print(f"Created release {plan.new_tag} on HEAD.")
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="Conventional Commit PR-title validator and SemVer release tool."
    )
    subparsers = parser.add_subparsers(dest="command", required=True)

    p_check = subparsers.add_parser("check-title", help="Validate a PR title.")
    p_check.add_argument("--title", default=None, help="PR title string (defaults to GITHUB_EVENT_PATH).")
    p_check.set_defaults(func=_cmd_check_title)

    for name, help_text in (
        ("plan", "Compute next SemVer tag and changelog without mutating git/GitHub."),
        ("release", "Create annotated tag, push tag, and publish GitHub Release."),
    ):
        sub = subparsers.add_parser(name, help=help_text)
        sub.add_argument(
            "--bump",
            choices=("auto", "patch", "minor", "major"),
            default="auto",
            help="Version bump mode (breaking changes always force major).",
        )
        sub.add_argument(
            "--initial-limit",
            type=int,
            default=100,
            help="Maximum commits included in initial release notes when no prior tag exists.",
        )
        sub.add_argument(
            "--repo",
            default=".",
            help="Path to the git repository (default: current directory).",
        )
        if name == "plan":
            sub.add_argument("--json", action="store_true", help="Output plan as JSON.")
            sub.add_argument("--notes-file", default=None, help="Optional path to write notes.")
            sub.set_defaults(func=_cmd_plan)
        else:
            sub.add_argument(
                "--dry-run",
                action="store_true",
                help="Print planned actions without tagging, pushing, or creating a release.",
            )
            sub.set_defaults(func=_cmd_release)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return int(args.func(args))


if __name__ == "__main__":
    sys.exit(main())
