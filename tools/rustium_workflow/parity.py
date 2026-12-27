"""Evidence-based parity accounting. A function name is only a suggested match."""

import re
from collections import Counter, defaultdict
from pathlib import Path

from .core import CODE, digest, fingerprint, key, read, require, safe, save
from .sources import Scanner


def token(name):
  return re.sub("[^a-z0-9]", "", name.split("::")[-1].lower())


def execution(repo, runs, identity):
  built, passed = set(), set()
  builds, tested = {}, []
  for rid in runs:
    folder = repo.state / "runs" / key(rid)
    result = read(folder / "result.json")
    require(result["id"] == rid, "Receipt ID mismatch")
    if (
      result.get("source") != identity
      or not result.get("stable")
      or not result.get("passed")
    ):
      continue
    for row in result["tasks"]:
      if row.get("status") != "passed":
        continue
      log = safe(folder, row["log"], "")
      require(
        log.is_file() and digest(log) == row["log_sha256"],
        f"Missing or changed evidence {log}",
      )
      if row["phase"] == "build" and result["phase"] == "build":
        built.update(row["targets"])
        builds.setdefault(rid, set()).update(row["targets"])
      elif row["phase"] == "test" and result["phase"] == "test":
        tested.append((result["build"], row["target"], row["passed"]))
  for build, target, names in tested:
    if target in builds.get(build, set()):
      passed.update((target, name) for name in names)
  return built, passed


def analyze(repo, args):
  scan = Scanner(repo, args.base)
  scope = {
    p
    for p in repo.select(
      (set(repo.paths) | scan.blobs.keys()), args.system, args.path
    )
    if p.endswith(CODE)
  }
  require(scope, "No matching source paths")
  originals = scan.original(p for p in scope if not p.endswith(".rs"))
  definitions = [
    (p, f)
    for p, row in originals.items()
    for f in row["symbols"]
    if f["test"] or not f["helper"]
  ]
  ledger = read(Path(args.mapping)) if args.mapping else {}
  if ledger:
    require(
      ledger["base"] == scan.base,
      "Mapping belongs to another original revision",
    )
  mappings = ledger.get("mappings", {})
  associated = {
    sid.split("#")[0]
    for _, f in definitions
    for sid in mappings.get(f["id"], {}).get("rust", [])
    + list(mappings.get(f["id"], {}).get("tests", {}))
  }
  systems = {repo.system(p) for p in scope}
  candidates = {
    p for p in repo.paths if p.endswith(".rs") and repo.system(p) in systems
  }
  current = scan.current(sorted(candidates | scope | associated))
  by_id = {f["id"]: f for row in current.values() for f in row["symbols"]}
  suggestions = defaultdict(list)
  rust = []
  summary = defaultdict(Counter)
  issues = []
  baseline_ids = {
    p: {f["id"] for f in r["symbols"]} for p, r in originals.items()
  }
  for path, row in current.items():
    system = repo.system(path)
    if path not in scope and path not in candidates:
      continue
    for f in row["symbols"]:
      if path.endswith(".rs"):
        if not f["helper"] or f["test"]:
          rust.append(f)
          summary[system]["rust_tests" if f["test"] else "rust_functions"] += 1
          suggestions[token(f["name"])].append(f["id"])
      elif not f["test"] and not f["helper"]:
        summary[system]["live_cpp_definitions"] += 1
        if path not in originals or f["id"] not in baseline_ids.get(
          path, set()
        ):
          summary[system]["new_cpp_signatures"] += 1
  for stage, rows in [("original", originals), ("current", current)]:
    for path, row in rows.items():
      if row["errors"]:
        issues.append(
          {"path": path, "stage": stage, "parse_findings": len(row["errors"])}
        )
  base_id = fingerprint({p: r["sha"] for p, r in originals.items()})
  identity = fingerprint(repo.identity())
  if args.template:
    require(repo.record, "Template export requires recording")
    target = Path(args.template)
    require(not target.exists(), f"Refusing to overwrite {target}")
    save(
      target,
      {
        "base": scan.base,
        "source": identity,
        "runs": [],
        "mappings": {
          f["id"]: {
            "rust": [],
            "tests": {},
            "ownership": "candidate",
            "review": "",
            "edges": {tag: [] for tag in f["edges"]},
          }
          for p, f in definitions
        },
      },
    )
  verified = ledger.get("source") == identity
  built, passed = (
    execution(repo, ledger.get("runs", []), identity)
    if verified
    else (set(), set())
  )
  rows = []
  for path, fn in definitions:
    system = repo.system(path)
    counts = summary[system]
    uid = fn["id"]
    mapping = mappings.get(uid, {})
    counts["original_tests" if fn["test"] else "original_functions"] += 1
    present = uid in by_id
    unchanged = present and by_id[uid]["hash"] == fn["hash"]
    tests = mapping.get("tests", {})
    mapped = mapping.get("rust", [])
    valid = bool(mapped) and all(
      t in by_id
      and not by_id[t]["test"]
      and not by_id[t]["helper"]
      and t.split("#")[0].endswith(".rs")
      and not by_id[t]["inside_bridge"]
      for t in mapped
    )
    if fn["test"]:
      valid = bool(tests) and any(
        t.split("#")[0].endswith(".rs") for t in tests
      )
    valid_tests = bool(tests) and all(
      t in by_id and by_id[t]["test"] for t in tests
    )
    missing = [
      tag
      for tag in fn["edges"]
      if not valid_tests
      or not set(mapping.get("edges", {}).get(tag, [])) & tests.keys()
    ]
    for tag in missing:
      counts["gap_" + tag] += 1
    if not valid_tests:
      counts["without_test_mapping"] += 1
    pairs = set()
    for test, details in tests.items():
      target, case = details["target"], details["case"]
      if test in by_id and by_id[test]["test"]:
        name = by_id[test]["name"]
        require(
          case == name
          or case.endswith("::" + name)
          or case.startswith(name + "/"),
          f"Case {case} does not match test {name}",
        )
      pairs.add((target, case))
    compiled = bool(pairs) and verified and all(t in built for t, c in pairs)
    executed = compiled and valid_tests and pairs <= passed
    ownership = mapping.get("ownership", "candidate")
    require(
      ownership in ("candidate", "bridge", "rust", "retired"),
      f"Unknown ownership {ownership}",
    )
    reviewed = bool(mapping.get("review", "").strip()) and verified
    status = "cpp" if present else "removed_unverified"
    if mapping and not verified:
      status = "stale"
    elif valid:
      status = "candidate"
      if reviewed and not fn["test"]:
        if ownership == "bridge":
          status = "bridge"
        elif ownership in ("rust", "retired") and (
          not unchanged or not present
        ):
          status = "rust_owned"
      if (
        valid_tests
        and not missing
        and executed
        and reviewed
        and not originals[path]["errors"]
        and not any(
          current[t.split("#")[0]]["errors"]
          for t in [*mapped, *tests]
          if t in by_id
        )
      ):
        if fn["test"]:
          status = "test_verified"
        elif (
          ownership == "retired"
          and not present
          and not current.get(path, {}).get("errors")
        ):
          status = "retired"
    counts[status] += 1
    counts["compiled"] += int(bool(compiled and valid))
    counts["executed"] += int(bool(executed and valid))
    rows.append(
      {
        "system": system,
        "original": uid,
        "line": fn["line"],
        "test": fn["test"],
        "edges": fn["edges"],
        "unmapped_edges": missing,
        "present": present,
        "unchanged": unchanged,
        "status": status,
        "compiled": bool(compiled and valid),
        "executed": bool(executed and valid),
        "mapped_tests": valid_tests,
        "suggestions": suggestions[token(fn["name"])][:5] if not valid else [],
      }
    )
  ids = {f["id"] for _, f in definitions}
  unknown = [
    uid for uid in mappings if uid.split("#")[0] in scope and uid not in ids
  ]
  report = {
    "base": scan.base,
    "original_digest": base_id,
    "source": identity,
    "systems": dict(summary),
    "parse_findings": issues,
    "unrecognized_mappings": unknown,
    "scope": "Recognized definitions and tests. Review macros, helper dependencies and platform gaps separately.",
  }
  if args.command == "parity":
    report.update(obligations=rows, rust=rust)
  gaps = any(r["status"] not in ("retired", "test_verified") for r in rows)
  return report, int(
    args.strict
    and (
      not rows
      or gaps
      or bool(issues or unknown)
      or any(c["new_cpp_signatures"] for c in summary.values())
    )
  )
