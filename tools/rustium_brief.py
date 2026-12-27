#!/usr/bin/env python3
"""Read-only Rustium resume report. Python 3.9+. No build, test, or lease acquisition."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys


def load(path):
    data = json.loads(path.read_text(encoding="utf-8-sig"))
    if not isinstance(data, dict):
        raise ValueError(f"Expected a JSON object in {path}")
    return data


def within(root, rel):
    path = (root / rel).resolve()
    if not path.is_relative_to(root):
        raise ValueError(f"Outside the specified root: {rel}")
    return path


def digest(path):
    if not path.is_file():
        return None if not path.exists() else "unexpected directory"
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(262144), b""):
            h.update(chunk)
    return h.hexdigest()


def inventory(root, requested):
    """Fetch only the requested component summaries, independently of the local checkpoint."""
    data = load(root / "docs/rust/net-migration-status.json")
    systems = {row["id"]: row for row in data["components"]}
    if "list" in requested:
        print(" ".join(systems))
        return 0
    unknown = set(requested) - systems.keys()
    if unknown:
        raise ValueError(f"Unknown systems {sorted(unknown)}. Use --system list.")
    print("Recorded inventory only. Reconcile current source, ownership and tests separately.")
    for key in dict.fromkeys(requested):
        row = systems[key]
        count = sum(f["component"] == key for f in data["inventory"])
        print(f"{key} | {count} recorded files | {', '.join(row['paths'])}")
        print("Depends on", ", ".join(row["depends_on"]) or "no listed systems")
        print("Work recorded |", row["remaining_work"])
        print("Boundaries |", row["seams"])
    return 0


def report(root, checkpoint):
    def git(*args):
        return subprocess.check_output(
            ["git", "--no-optional-locks", "-C", str(root), *args],
            encoding="utf-8", errors="strict").rstrip("\n")

    data = load(checkpoint)
    if root != Path(data["root"]).resolve() or root != Path(git("rev-parse", "--show-toplevel")).resolve():
        raise ValueError("Confirm the checkout and checkpoint belong together")
    branch = git("branch", "--show-current")
    head = git("rev-parse", "HEAD")
    trees = sum(line.startswith("worktree ") for line in git("worktree", "list", "--porcelain").splitlines())
    print(f"{root} | {branch or 'detached'} {head[:12]} | worktrees {trees}")
    print(f"Saved {data['time']} | {data['status']}")
    issues = []
    if (head, branch) != (data["head"], data["branch"]):
        issues.append("HEAD or branch differs")

    # A single scoped status includes staged, unstaged, added and untracked paths.
    raw = git("status", "--porcelain=v1", "--no-renames", "-z", "-uall", "--", "net", "AGENTS.md")
    dirty = {s[3:]: s[:2] for s in raw.split("\0") if s}
    new = {p for p, status in dirty.items() if status == "??"}
    expected = data["sha256"]
    if (not isinstance(expected, dict)
            or data.get("clean", False) is not (expected == {})
            or any(p != "AGENTS.md" and not p.startswith("net/") for p in expected)):
        raise ValueError("Unexpected checkpoint scope")
    changed = {p for p, sha in expected.items() if digest(within(root, p)) != sha}
    drift = (set(dirty) ^ set(expected)) | changed | (new ^ set(data["new"]))
    if drift:
        issues.append(f"{len(drift)} differing paths, first few " + ", ".join(sorted(drift)[:5]))
    print(f"net + AGENTS.md | {len(dirty)} dirty, {len(new)} untracked | {len(changed)} changed hashes")
    if any(code[0] not in " ?" for code in dirty.values()):
        print("Index contains staged or unresolved paths. Inspect before editing.")

    out = within(root, data["existing_output"])
    markers = ("args.gn", "build.ninja", ".ninja_log", ".ninja_deps")
    missing = [n for n in markers if not (out / n).is_file() or not (out / n).stat().st_size]
    if missing:
        issues.append("Missing/empty cache markers " + ", ".join(missing))
    else:
        print(f"Saved output {out.name} | markers present | args SHA256 {digest(out / 'args.gn')[:12]}")
    ci = root / "tools/ci"
    focus_path = ci / "network-focus.json"
    cases_path = ci / "network-validation-inventory.json"
    if not any(path.exists() for path in (focus_path, cases_path, ci / "build_network_consumers.py")):
        print("Focused CI unavailable on this revision.")
    else:
        focus = load(focus_path)
        cases = load(cases_path)["cases"]
        allowed = [c for c in cases if c["family"] == focus["family"]
                   and c["target"] not in focus["separate_configuration"]]
        print(f"Focused CI {focus['family']} | {len(allowed)}/{len(cases)} programs in scope "
              "| requires clean reviewed HEAD")
    print("Snapshot only. Check active jobs, ownership and the native lock before writes.")
    if issues:
        for issue in issues:
            print("RECONCILE", issue)
        return 1
    print("Saved HEAD, branch, path sets and working-file hashes match. No build result inferred.")
    return 0


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1],
                     help="Source checkout (defaults to the one containing this tool)")
    cli.add_argument("--system", nargs="+", help="Inventory only, e.g. --system quic dns or --system list")
    cli.add_argument("--checkpoint", type=Path,
                     help="Receipt (defaults to .scratch/rustium/checkpoint.json in the checkout)")
    opts = cli.parse_args()
    root = opts.root.resolve()
    try:
        if opts.system:
            sys.exit(inventory(root, opts.system))
        checkpoint = opts.checkpoint or root / ".scratch/rustium/checkpoint.json"
        if not checkpoint.is_file():
            raise ValueError(f"No checkpoint at {checkpoint}. Supply --checkpoint PATH or reconcile manually.")
        sys.exit(report(root, checkpoint.resolve()))
    except (OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as err:
        print(f"Cannot verify snapshot: {err}", file=sys.stderr)
        sys.exit(2)
