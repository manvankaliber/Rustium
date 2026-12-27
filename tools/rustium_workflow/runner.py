"""Plan by configuration. Opt-in local runs never provision or clean a build."""

from __future__ import annotations

import json
import os
import platform
import re
import subprocess
import time
from pathlib import Path

from .core import (
  digest,
  fingerprint,
  key,
  native,
  now,
  read,
  require,
  safe,
  save,
)
from .gn import Graph, label, ordinary
from .reports import failures

MARKERS = ("args.gn", "build.ninja", ".ninja_log", ".ninja_deps")


def configuration(out):
  require(
    all(
      (out / file).is_file() and (out / file).stat().st_size for file in MARKERS
    ),
    f"Missing warm output markers in {out}",
  )
  args = (out / "args.gn").read_text(encoding="utf-8")
  settings = dict(re.findall(r"(?m)^\s*(\w+)\s*=\s*([^\s#]+)", args))
  quic = settings.get("enable_quic_proxy_support") == "true"
  probe = settings.get("rustium_reference_probe") == "true"
  require(not (quic and probe), "Mixed QUIC and reference output")
  graph = (out / "build.ninja").read_text(encoding="utf-8", errors="replace")
  require(
    re.search(r"(?m)^pool build_toolchain_link_pool\s+depth = 1\s*$", graph),
    f"Expected a single-link pool in {out}",
  )
  targets = set(
    re.findall(r"(?m)^build (net(?:/[\w.-]+)*\$:[\w.-]+): phony ", graph)
  )
  return (
    "reference" if probe else "quic" if quic else "ordinary",
    {v.replace("$:", ":") for v in targets},
    digest(out / "args.gn"),
  )


def outputs(repo, args):
  choices = dict(
    ordinary=args.out, quic=args.quic_out, reference=args.reference_out
  )
  saved = read(repo.state / "checkpoint.json", {})
  if not choices["ordinary"]:
    choices["ordinary"] = saved.get("existing_output")
  return choices


def toolchain(repo):
  return {
    path: digest(repo.root / path)
    for path in (
      "third_party/ninja/ninja.exe",
      "buildtools/win/gn.exe",
      "third_party/rust-toolchain/bin/rustc.exe",
      "third_party/llvm-build/Release+Asserts/bin/clang-cl.exe",
    )
  }


def make_plan(repo, args):
  graph = Graph(repo)
  options = outputs(repo, args)
  changes = repo.select(repo.status(), args.system, args.path)
  if args.path:
    changes = sorted(
      set(changes) | set(repo.select(repo.paths, args.system, args.path))
    )
  if args.system and not changes:
    changes = repo.select(repo.paths, args.system)
  manual = {label(t) for t in args.target}
  require(all(ordinary(t) for t in manual), "Campaign targets are deferred")
  why = {}
  configs = {}
  for kind, path in options.items():
    if not path:
      continue
    out = safe(repo.root, path, "out/")
    found, known, sha = configuration(out)
    require(found == kind, f"{path} is {found}, expected {kind}")
    if kind == "ordinary":
      saved = read(repo.state / "checkpoint.json", {})
      if saved.get("existing_output") == path and saved.get("args_sha256"):
        require(saved["args_sha256"] == sha, "Checkpoint arguments changed")
    configs[kind] = (known, sha)
  known = configs.get("ordinary", (set(), None))[0]
  if args.all:
    selected = (
      set(graph.inventory)
      | set(graph.units.values())
      | {t for t in (known or graph.kinds) if graph.test(t)}
    )
    selected.update(manual)
    affected, why = graph.impacted(repo, changes, known)
    selected.update(affected)
  elif manual:
    selected = manual
  else:
    selected, why = graph.impacted(repo, changes, known)
  groups = {}
  for target in sorted(selected):
    if not ordinary(target):
      continue
    label(target)
    name = target.split(":")[-1]
    if (
      name in graph.separate
      or name == "connection_jobs_upper_rust_jobs_perftests"
    ):
      kind = "quic"
    elif "reference_probe" in name:
      kind = "reference"
    else:
      kind = "ordinary"
    known, sha = configs.get(kind, (set(), None))
    group = groups.setdefault(
      kind,
      {
        "out": options[kind],
        "args_sha256": sha,
        "targets": [],
        "tests": [],
        "new_or_unresolved": [],
      },
    )
    group["targets"].append(target)
    if graph.test(target):
      group["tests"].append(target)
    if target not in known:
      group["new_or_unresolved"].append(target)
  return {
    "groups": groups,
    "unresolved_sources": why,
    "changed_paths": len(changes),
    "jobs": args.jobs,
    "head": repo.head,
  }, graph


def environment(repo):
  """Reuse the laptop's pinned Python cache. No installation or network setup."""
  env = dict(os.environ, CR_SOURCE_ROOT=str(repo.root), UV_OFFLINE="1")
  cache = repo.root.parent / "vpython-cache"
  pins = cache / "network-environments.json"
  if pins.exists():
    manifest = read(pins)
    chromium = manifest["environments"]["chromium"]
    require(
      digest(Path(chromium["executable"])) == chromium["sha256"],
      "Stale Python cache",
    )
    for field, path in (
      ("toml", "vpython.toml"),
      ("lock", "vpython.toml.uv.lock"),
    ):
      require(
        digest(repo.root / path)
        == manifest["pins"]["specs"]["chromium"][field],
        "Python inputs changed",
      )
    env["VPYTHON_VIRTUALENV_ROOT"] = str(cache)
  tmp = repo.root.parent / "tmp"
  if tmp.is_dir():
    env.update(TEMP=str(tmp), TMP=str(tmp))
  return env


def compiled_outputs(out):
  """Keep the last observed record for each compiled output across Ninja log compaction."""
  outputs = {}
  with (out / ".ninja_log").open("rb") as stream:
    for line in stream:
      parts = line.rstrip(b"\r\n").split(b"\t")
      if len(parts) >= 5 and parts[3].endswith(
        (b".obj", b".o", b".rlib", b".rmeta")
      ):
        outputs[parts[3]] = tuple(parts[:3] + parts[4:])
  return outputs


def invoke(repo, command, env, log):
  start = time.monotonic()
  with log.open("xb") as f:
    status = subprocess.run(
      command,
      cwd=repo.root,
      env=env,
      stdout=f,
      stderr=subprocess.STDOUT,
      check=False,
    ).returncode
  seconds = round(time.monotonic() - start, 3)
  return dict(
    command=[str(v) for v in command],
    log=log.name,
    log_sha256=digest(log),
    seconds=seconds,
    exit=status,
    status="passed" if not status else "failed",
  )


def test_kind(case, out, name):
  if name == "http_response_info_rust_differential_tests":
    return "differential"
  if (out / (name + "__rust_unittest_exes.txt")).is_file():
    return "rust"
  return case.get("kind", "gtest")


def results(mode, log, summary, case, root):
  if mode == "gtest":
    data = read(summary)
    runs = data["per_iteration_data"]
    require(len(runs) == 1, "Expected one gtest iteration")
    states = {
      name: (values[0]["status"] if len(values) == 1 else "RETRIED")
      for name, values in runs[0].items()
    }
    passed = [k for k, s in states.items() if s == "SUCCESS"]
    skipped = [k for k, s in states.items() if s == "SKIPPED"]
    failed = [k for k, s in states.items() if s not in ("SUCCESS", "SKIPPED")]
    require(passed and not failed, f"Failed or empty gtest suite: {failed[:8]}")
    return dict(
      passed=passed,
      skipped=skipped,
      disabled=len(data.get("disabled_tests", [])),
    )
  output = log.read_text(encoding="utf-8", errors="replace")
  if mode == "rust":
    counts = re.findall(
      r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored;.*?(\d+) filtered out;",
      output,
    )
    total = sum(int(n) for n, _, _ in counts)
    require(
      total >= max(1, case.get("expected_tests", 0))
      and all(int(f) == 0 for _, _, f in counts)
      and "test result: FAILED" not in output,
      "Empty, incomplete or failed Rust suite",
    )
    names = re.findall(r"(?m)^test (.+?) \.\.\. ok\s*$", output)
    require(len(names) == total, "Rust test names/count mismatch")
    return dict(passed=names, skipped_count=sum(int(n) for _, n, _ in counts))
  if mode == "differential":
    require(
      "1000000 differential state inputs plus exhaustive current prefixes"
      in output,
      "Missing differential completion proof",
    )
    return dict(passed=["differential"], inputs=1000000)
  proof = case["completion"]
  method = proof["method"]
  if method == "exact-completion-message":
    require(proof["message"] in output, "Missing workload completion")
  elif method == "json-cases":
    rows = [
      json.loads(line) for line in output.splitlines() if line.startswith("{")
    ]
    rows = [row for row in rows if proof["key"] in row]
    require(
      sorted(row[proof["key"]] for row in rows) == sorted(case["case_ids"]),
      "Wrong workloads",
    )
    require(
      not proof.get("verified_required")
      or all(row.get("verified") is True for row in rows),
      "Unverified workloads",
    )
  elif method == "silent-checked-loop":
    entry = case["entrypoint"]
    require(
      digest(safe(root, entry["path"])) == entry["sha256"],
      "Workload source changed",
    )
  else:
    raise ValueError(f"Unknown workload proof {method}")
  return dict(
    passed=["verify-only"], workloads=case["expected_workloads"], proof=proof
  )


def check_run(repo, args):
  require(repo.record, "Execution requires durable receipts")
  require(
    os.name == "nt" and platform.node().lower() == "hqc-van_kaliber",
    "Native execution is restricted to the configured Windows laptop",
  )
  require(args.execute, "Execution requires --execute")


def build(repo, args):
  if not args.execute:
    plan, _ = make_plan(repo, args)
    return plan, 0
  check_run(repo, args)
  with native(repo.root):
    plan, _ = make_plan(repo, args)
    require(
      plan["groups"] and not plan["unresolved_sources"],
      "No targets or unresolved source paths. Review plan.",
    )
    require(
      all(g["out"] for g in plan["groups"].values()),
      "Missing configuration, provide all outputs",
    )
    ninja = repo.root / "third_party/ninja/ninja.exe"
    require(ninja.is_file(), "Existing Ninja required")
    env = environment(repo)
    directory = repo.state / "runs" / repo.run_id
    directory.mkdir(parents=True)
    result = {
      "id": repo.run_id,
      "phase": "build",
      "time": now(),
      "source": fingerprint(repo.identity()),
      "plan": plan,
      "tasks": [],
      "toolchain": toolchain(repo),
      "stable": False,
    }
    save(directory / "result.json", result)
    for config, group in plan["groups"].items():
      out = safe(repo.root, group["out"], "out/")
      log = directory / (config + ".log")
      cmd = [
        str(ninja),
        "-C",
        str(out),
        "-j" + str(args.jobs),
        "-k",
        "0",
        *group["targets"],
      ]
      # Ninja evaluates its regeneration rule itself, once for the full target set.
      previous = compiled_outputs(out)
      row = invoke(repo, cmd, env, log)
      current = compiled_outputs(out)
      row["rebuilt_outputs"] = sum(
        current[k] != previous[k] for k in current.keys() & previous.keys()
      )
      row["new_compiled_outputs"] = len(current.keys() - previous.keys())
      row.update(
        phase="build", config=config, targets=group["targets"], executables={}
      )
      result["tasks"].append(row)
      save(directory / "result.json", result)
      report = failures(repo, log)
      row["diagnostics"] = report
      repo.counts.update(
        {
          "builds": 1,
          "ninja_steps": report["steps"],
          "compilations": report["compilations"],
          "rebuilt_outputs": row["rebuilt_outputs"],
          "new_compiled_outputs": row["new_compiled_outputs"],
          "build_ms": round(row["seconds"] * 1000),
        }
      )
      kind, _, sha = configuration(out)
      require(
        kind == config and sha == group["args_sha256"],
        "Build configuration changed",
      )
      row["graph"] = digest(out / "build.ninja")
      if row["exit"] == 0:
        for target in group["tests"]:
          exe = out / (target.split(":")[-1] + ".exe")
          if not exe.is_file():
            row.update(
              status="failed", error=f"Test executable missing: {exe.name}"
            )
            break
          row["executables"][target] = digest(exe)
      save(directory / "result.json", result)
    require(
      toolchain(repo) == result["toolchain"], "Toolchain changed during build"
    )
    return finish(repo, directory, result)


def finish(repo, directory, result):
  result["stable"] = result["source"] == fingerprint(repo.identity())
  result["passed"] = (
    bool(result["tasks"])
    and result["stable"]
    and all(r["status"] == "passed" for r in result["tasks"])
  )
  save(directory / "result.json", result)
  return {
    "run": repo.run_id,
    "receipt": str(directory / "result.json"),
    "passed": result["passed"],
    "tasks": [
      {
        k: v
        for k, v in row.items()
        if k in ("status", "error", "log", "target", "config", "seconds")
      }
      for row in result["tasks"]
    ],
  }, int(not result["passed"])


def test(repo, args):
  directory = repo.state / "runs" / key(args.built)
  result = read(directory / "result.json")
  require(
    result["phase"] == "build" and result.get("passed") and result["stable"],
    "Need successful stable build",
  )
  plan = result["plan"]
  requested = {label(value) for value in args.target}
  available = {test for g in plan["groups"].values() for test in g["tests"]}
  require(available and requested <= available, "No matching built tests")
  if not args.execute:
    return {"build": args.built, "tests": sorted(requested or available)}, 0
  check_run(repo, args)
  with native(repo.root):
    require(
      result["source"] == fingerprint(repo.identity()),
      "Source differs from build",
    )
    require(
      toolchain(repo) == result["toolchain"], "Toolchain differs from build"
    )
    env = environment(repo)
    graph = Graph(repo)
    directory = repo.state / "runs" / repo.run_id
    directory.mkdir(parents=True)
    report = {
      "id": repo.run_id,
      "phase": "test",
      "time": now(),
      "build": args.built,
      "source": result["source"],
      "tasks": [],
      "stable": False,
    }
    save(directory / "result.json", report)
    for build_task in result["tasks"]:
      config = build_task["config"]
      group = plan["groups"][config]
      out = safe(repo.root, group["out"], "out/")
      kind, _, sha = configuration(out)
      require(
        kind == config
        and sha == group["args_sha256"]
        and digest(out / "build.ninja") == build_task["graph"],
        "Graph or arguments changed",
      )
      for target in group["tests"]:
        if requested and target not in requested:
          continue
        require(label(target) == target, "Invalid test target")
        name = target.split(":")[-1]
        exe = out / (name + ".exe")
        require(
          exe.is_file() and digest(exe) == build_task["executables"][target],
          "Executable changed",
        )
        prefix = config + "-" + str(len(report["tasks"])) + "-" + name
        log = directory / (prefix + ".log")
        summary = directory / (prefix + ".json")
        case = graph.inventory.get(target, {})
        mode = test_kind(case, out, name)
        flags = {
          "rust": ["--test-threads=1"],
          "workload": ["--verify-only"],
          "differential": [],
          "gtest": [
            "--test-launcher-jobs=4",
            "--test-launcher-retry-limit=0",
            "--test-launcher-summary-output=" + str(summary),
          ],
        }
        row = invoke(repo, [str(exe), *flags[mode]], env, log)
        row.update(phase="test", target=target, mode=mode, config=config)
        if row["exit"] == 0:
          try:
            row.update(results(mode, log, summary, case, repo.root))
          except (KeyError, ValueError, OSError, TypeError) as err:
            row.update(status="failed", error=str(err))
        if row["status"] == "failed":
          row["diagnostics"] = failures(repo, log)
        report["tasks"].append(row)
        save(directory / "result.json", report)
    return finish(repo, directory, report)
