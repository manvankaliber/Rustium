"""CLI for the Network migration. Global options precede the command."""

import argparse
import contextlib
import io
import json
import subprocess
import sys
from pathlib import Path

import rustium_brief

from . import delivery, parity, preflight, reports, runner
from .core import Repo, digest, native, now, read, require, safe, save


def parser():
  cli = argparse.ArgumentParser(description=__doc__)
  cli.add_argument("--root", default=str(Path(__file__).resolve().parents[2]))
  cli.add_argument(
    "--no-record",
    action="store_true",
    help="Disable private history and analysis cache for read-only checks",
  )
  cli.add_argument(
    "--json", action="store_true", help="Full machine-readable output"
  )
  cli.add_argument(
    "--limit", type=int, default=10, help="Items per concise section"
  )
  sub = cli.add_subparsers(dest="command", required=True)

  def cmd(name, help):
    return sub.add_parser(name, help=help, description=help)

  def scope(p):
    p.add_argument("--system", action="append", default=[])
    p.add_argument(
      "--path",
      action="append",
      default=[],
      help="Network path or directory, repeatable",
    )

  p = cmd("resume", "Verify the latest local source and warm-output checkpoint")
  p.add_argument("--checkpoint")
  p = cmd(
    "checkpoint", "Save a new verified snapshot, preserving the previous one"
  )
  p.add_argument(
    "--out", required=True, help="Existing checkout-relative ordinary output"
  )
  p.add_argument("--status", required=True)
  p = cmd("inspect", "Prepare a compact worker brief for one or more systems")
  p.add_argument("system", nargs="+")
  for name, description in (
    (
      "preflight",
      "Check changed source, GN, modules, bridges and stale fields",
    ),
    ("parity", "Inventory original obligations and current Rust matches"),
    (
      "progress",
      "Report recognized definitions, ownership, gaps and evidence by system",
    ),
  ):
    p = cmd(name, description)
    scope(p)
    p.add_argument(
      "--base",
      default="HEAD",
      help="Immutable original commit or resolvable Git revision",
    )
    p.add_argument(
      "--strict",
      action="store_true",
      help="Fail on review findings or unresolved obligations",
    )
    if name == "preflight":
      p.add_argument("--all", action="store_true")
    else:
      p.add_argument("--mapping", help="Reviewed mapping JSON")
      p.add_argument("--template", help="Create a new editable mapping file")
  p = cmd("assign", "Claim paths and capture pre-edit hashes")
  p.add_argument("owner")
  p.add_argument("system")
  p.add_argument(
    "--path",
    action="append",
    default=[],
    help="Exact source or planned addition, repeatable",
  )
  p.add_argument(
    "--whole-system",
    action="store_true",
    help="Include all existing non-shared sources of the chosen system",
  )
  p.add_argument("--shared", action="append", default=[])
  p.add_argument("--dependency", action="append", default=[])
  p.add_argument("--out", required=True)
  p = cmd("deliver", "Package only changed files from an isolated proposal")
  p.add_argument("assignment")
  p.add_argument("--source", required=True)
  p.add_argument("--out", required=True)
  p.add_argument(
    "--tests", required=True, help="Actual test status or pending obligations"
  )
  p.add_argument("--delete", action="append", default=[])
  p = cmd("integrate", "Check deliveries. Require --apply to install")
  p.add_argument("bundles", nargs="+")
  p.add_argument("--allow-delete", action="store_true")
  p.add_argument("--accept-shared", action="store_true")
  p.add_argument("--apply", action="store_true")
  p = cmd("release", "Release a finished worker's local claims after handoff")
  p.add_argument("owner")
  for name in ("plan", "build", "test"):
    p = cmd(
      name,
      {
        "plan": "Resolve affected targets without execution",
        "build": "Plan a warm build, execute only with --execute",
        "test": "List built tests, execute only with --execute",
      }[name],
    )
    p.add_argument(
      "--target",
      action="append",
      default=[],
      help="Explicit GN label, overrides inferred targets",
    )
    if name != "plan":
      p.add_argument("--execute", action="store_true")
    if name == "test":
      p.add_argument(
        "--built", required=True, help="Successful build receipt ID"
      )
      continue
    scope(p)
    p.add_argument("--all", action="store_true")
    p.add_argument("--jobs", type=int, choices=range(4, 9), default=4)
    for option in ("out", "quic-out", "reference-out"):
      p.add_argument("--" + option, help="Existing checkout-relative output")
  p = cmd("diagnose", "Group errors in a raw Ninja, compiler or test log")
  p.add_argument("log")
  p = cmd("remember", "Save a repair with its local verification evidence")
  p.add_argument("system")
  for name in ("pattern", "fix", "evidence"):
    p.add_argument("--" + name, required=True)
  p = cmd("lookup", "Search private repair history")
  p.add_argument("query", nargs="?", default="")
  p.add_argument("--system", action="append", default=[])
  p = cmd("usage", "Add measured provider or agent counters")
  p.add_argument("--agent")
  for name in (
    "input-tokens",
    "output-tokens",
    "cached-tokens",
    "command-count",
    "repeated-commands",
    "file-reads",
    "repeated-reads",
  ):
    p.add_argument("--" + name, type=int)
  p.add_argument("--startup-seconds", type=float)
  p.add_argument("--quota-left", type=float)
  cmd(
    "metrics", "Aggregate local command costs, repetitions and reported usage"
  )
  return cli


def checkpoint(repo, args):
  require(repo.record, "Saving a checkpoint requires recording")
  with native(repo.root):
    output = safe(repo.root, args.out, "out/")
    kind, _, sha = runner.configuration(output)
    require(kind == "ordinary", "Use the ordinary build output")
    identity = repo.identity()
    status = repo.status()
    changed = identity["changes"]
    if repo.git("status", "--porcelain", "--", "AGENTS.md"):
      changed["AGENTS.md"] = digest(repo.root / "AGENTS.md")
    require(changed, "No unfinished working changes to checkpoint")
    data = {
      "root": str(repo.root),
      "head": identity["head"],
      "time": now(),
      "status": args.status,
      "branch": repo.git("branch", "--show-current"),
      "sha256": changed,
      "args_sha256": sha,
      "existing_output": args.out,
      "new": [p for p, v in status.items() if v == "??"],
    }
    temp = repo.state / "checkpoints" / (repo.run_id + ".json")
    save(temp, data)
    with contextlib.redirect_stdout(io.StringIO()):
      require(rustium_brief.report(repo.root, temp) == 0, "Checkpoint drift")
    target = repo.state / "checkpoint.json"
    if target.exists():
      save(temp.with_name(repo.run_id + "-prior.json"), read(target))
    save(target, data)
    return {"checkpoint": str(target), "paths": len(changed), "head": repo.head}


def resume(repo, args):
  path = (
    Path(args.checkpoint) if args.checkpoint else repo.state / "checkpoint.json"
  )
  if not path.exists() and not args.checkpoint:
    return {
      "head": repo.head,
      "branch": repo.git("branch", "--show-current"),
      "network_changes": len(repo.status()),
      "snapshot": "No saved checkpoint. Reconcile ownership and live jobs.",
    }, 0
  data = read(path)
  with contextlib.redirect_stdout(io.StringIO()) as out:
    code = rustium_brief.report(repo.root, path)
  lines = out.getvalue().splitlines()
  if data.get("args_sha256") and data["args_sha256"] != digest(
    safe(repo.root, data["existing_output"], "out/") / "args.gn"
  ):
    lines.append("RECONCILE saved build arguments changed")
    code = 1
  owners = read(repo.state / "owners.json", {})
  return {
    "snapshot": lines,
    "local_owners": sorted({v["owner"] for v in owners.values()}),
  }, code


def dispatch(repo, args):
  command = args.command
  if command == "resume":
    return resume(repo, args)
  if command == "preflight":
    return preflight.run(repo, args)
  if command in ("parity", "progress"):
    return parity.analyze(repo, args)
  if command == "plan":
    return runner.make_plan(repo, args)[0], 0
  if command == "build":
    return runner.build(repo, args)
  if command == "test":
    return runner.test(repo, args)
  if command == "diagnose":
    return reports.failures(repo, args.log, args.limit), 0
  if command == "lookup":
    return reports.lookup(repo, args.system, args.query), 0
  if command == "metrics":
    return reports.metrics(repo), 0
  fn = {
    "assign": delivery.assignment,
    "deliver": delivery.package,
    "integrate": delivery.integrate,
    "release": delivery.release,
    "inspect": reports.inspect,
    "remember": reports.remember,
    "usage": reports.usage,
    "checkpoint": checkpoint,
  }[command]
  return fn(repo, args), 0


def display(data, args):
  if args.json:
    print(json.dumps(data, sort_keys=True))
    return
  if args.command == "resume" and isinstance(data["snapshot"], list):
    print(*data["snapshot"], sep="\n")
    print("Local owners:", ", ".join(data["local_owners"]) or "none recorded")
    return
  if args.command == "inspect":
    print("HEAD", data["head"], data["note"])
    for item in data["systems"]:
      print(
        item["system"],
        " ".join(item["scope"]),
        "| depends on",
        ", ".join(item["dependencies"]),
      )
      print("Boundary", item["boundaries"])
      print("Lead-owned", ", ".join(item["shared_owners"]))
      for name in (
        "changed",
        "cpp",
        "rust",
        "test_files",
        "targets",
        "assignments",
      ):
        section = item[name]
        print(name, section["total"], ", ".join(map(str, section["items"])))
      print(
        "External headers", ", ".join(p for p, _ in item["external_headers"])
      )
      for fix in item["prior_fixes"]:
        print(
          "Prior fix" if fix["evidence_intact"] else "Recheck evidence",
          fix["pattern"],
          fix["fix"],
        )
    return
  if args.command == "preflight":
    print(
      f"{data['checked']} paths, {data['errors']} errors, {data['review']} to review"
    )
    for f in data["findings"][: args.limit]:
      print(f"{f['path']}:{f['line']} {f['level']} {f['code']} {f['detail']}")
    return
  if args.command in ("parity", "progress"):
    print(data["scope"], "Original", data["base"])
    for name, counts in sorted(data["systems"].items()):
      print(name, " ".join(f"{k}={v}" for k, v in sorted(counts.items()) if v))
    print(
      len(data["parse_findings"]),
      "files with parser findings;",
      len(data["unrecognized_mappings"]),
      "unknown mappings",
    )
    for item in data.get("obligations", [])[: args.limit]:
      print(
        item["original"],
        item["status"],
        "gaps",
        ",".join(item["unmapped_edges"]),
      )
    return
  if args.command in ("build", "plan") and "groups" in data:
    print(
      "Plan only.",
      data["changed_paths"],
      "changed paths;",
      len(data["unresolved_sources"]),
      "unresolved",
    )
    for config, group in data["groups"].items():
      print(
        config,
        group["out"] or "OUTPUT REQUIRED",
        len(group["targets"]),
        "targets",
        len(group["tests"]),
        "tests",
        len(group["new_or_unresolved"]),
        "pending GN confirmation",
      )
      print(" ".join(group["targets"][: args.limit]))
    return
  if isinstance(data, list):
    data = data[: args.limit]
  if args.command in ("assign", "deliver"):
    data = dict(data, files=len(data["files"]))
  print(json.dumps(data, indent=2))


def main(argv=None):
  args = parser().parse_args(argv)
  repo = None
  code = 2
  try:
    require(args.limit > 0, "Use a positive limit")
    repo = Repo(args.root, not args.no_record)
    data, code = dispatch(repo, args)
    display(data, args)
  except (
    OSError,
    ValueError,
    TypeError,
    KeyError,
    subprocess.CalledProcessError,
  ) as e:
    print(f"Rustium: {e}", file=sys.stderr)
    code = 2
  finally:
    if repo and args.command != "metrics":
      try:
        repo.event(args, code)
      except OSError as err:
        print(f"Telemetry unavailable: {err}", file=sys.stderr)
  return code
