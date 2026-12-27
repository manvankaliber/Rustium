"""Compact diagnostics, private repair history, system briefs and observed costs."""

import re
import time
from collections import Counter
from pathlib import Path

from .core import CODE, SHARED, digest, read, require
from .gn import Graph

ERROR = re.compile(
  r"(?:^|:\s*|\s)(?:fatal )?error(?:\[([A-Z]\d+)\]|\s+([A-Z]+\d+))?\s*:\s*(.+)",
  re.I,
)
LOCATION = re.compile(
  r"((?:[\w./\\:+-]+[/\\])?net[/\\][^():\n]+?)(?:\(|:)(\d+)(?:[:,]\d+)?\)?"
)
ANSI = re.compile(r"\x1b\[[\d;]*m")


def failures(repo, path, limit=15):
  grouped = {}
  pending = None
  target = ""
  last = []
  steps = compiled = 0

  def add(problem):
    message, code, location, lineno, task = problem
    location = location.replace("\\", "/")
    match = re.search(r"(?:^|/)(net/.*)", location)
    source = match[1] if match else ""
    system = repo.system(source) if source else "unassigned"
    normalized = re.sub(r"\s+", " ", message).strip()
    signature = (system, code, normalized)
    row = grouped.setdefault(
      signature,
      {
        "system": system,
        "message": normalized[:380],
        "code": code,
        "count": 0,
        "locations": [],
        "task": task[:160],
        "log_line": lineno,
      },
    )
    row["count"] += 1
    if source and source not in row["locations"] and len(row["locations"]) < 4:
      row["locations"].append(source)

  with Path(path).open("r", encoding="utf-8", errors="replace") as stream:
    for i, raw in enumerate(stream, 1):
      line = ANSI.sub("", raw.strip())[:4096]
      if not line:
        continue
      last = (last + [line[:220]])[-3:]
      if re.match(r"\[\d+/\d+\]", line):
        steps += 1
        compiled += int(
          bool(
            re.search(r"\b(?:CXX?|CC|RUSTC?|CXX_MODULE|COMPILE)\b", line, re.I)
          )
        )
      if line.startswith("FAILED:"):
        target = line[7:].strip()
      loc = LOCATION.search(line)
      if pending and loc and line.startswith(("-->", ":::")):
        pending[2] = loc[0]
        add(pending)
        pending = None
        continue
      match = ERROR.search(line)
      if match:
        code = match[1] or match[2] or "error"
        message = match[3]
        if re.match(
          r"(aborting due to|could not compile|linker command failed)", message
        ):
          continue
      elif re.match(
        r"(?:\[  FAILED  \]|FAILED\s+\S|test .* \.\.\. FAILED$)", line
      ):
        code, message = "test", line
      else:
        continue
      if pending:
        add(pending)
      pending = [message, code, loc[0] if loc else "", i, target]
      if loc:
        add(pending)
        pending = None
  if pending:
    add(pending)
  items = list(grouped.values())
  knowledge = list(repo.records("knowledge"))
  for row in items[:limit]:
    row["hints"] = [
      f["fix"]
      for f in knowledge
      if f["system"] in (row["system"], "*")
      and f["pattern"].lower() in (row["code"] + " " + row["message"]).lower()
      and digest(Path(f["evidence"])) == f["sha256"]
    ][-3:]
  return {
    "log": str(path),
    "steps": steps,
    "compilations": compiled,
    "groups": len(items),
    "diagnostics": sum(i["count"] for i in items),
    "likely_causes": items[:limit],
    "last_lines": [] if items else last,
  }


def remember(repo, args):
  require(args.system in repo.systems or args.system == "*", "Unknown system")
  require(
    all(v.strip() for v in (args.pattern, args.fix, args.evidence)),
    "Include the symptom, fix and evidence",
  )
  path = Path(args.evidence).resolve()
  require(
    path.is_file() and path.stat().st_size,
    "Provide an existing verification log or report",
  )
  row = {
    "system": args.system,
    "pattern": args.pattern,
    "fix": args.fix,
    "evidence": str(path),
    "sha256": digest(path),
    "revision": repo.head,
  }
  repo.journal("knowledge", row)
  return row


def lookup(repo, systems, query):
  found = []
  for row in repo.records("knowledge"):
    if systems and row["system"] not in (*systems, "*"):
      continue
    if query.casefold() not in (row["pattern"] + " " + row["fix"]).casefold():
      continue
    row["evidence_intact"] = digest(Path(row["evidence"])) == row["sha256"]
    found.append(row)
  return found[::-1]


def inspect(repo, args):
  graph = Graph(repo)
  selected = repo.select(repo.paths, args.system)
  dirty = repo.status()
  claims = read(repo.state / "owners.json", {})
  rows = []
  for system in args.system:
    component = repo.systems[system]
    files = [
      p for p in selected if repo.system(p) == system and p.endswith(CODE)
    ]

    def rank(p):
      changed = p in dirty
      return (not changed, not p.endswith((".cc", ".rs")), p)

    tests = sorted(
      (p for p in files if re.search("test|mock|peer", p)), key=rank
    )
    testset = set(tests)
    impl = sorted(
      (
        p
        for p in files
        if p not in testset and p.endswith((".cc", ".mm", ".cpp"))
      ),
      key=rank,
    )
    rust = sorted(
      (p for p in files if p not in testset and p.endswith(".rs")), key=rank
    )
    targets = sorted({t for p in files for t in graph.by_file[p]})
    edges = Counter(
      d
      for p in files
      for d in repo.rows.get(p, {}).get("dependencies", [])
      if d.startswith("net/") and repo.system(d) != system
    )

    def section(values):
      return {"total": len(values), "items": values[: args.limit]}

    rows.append(
      {
        "system": system,
        "scope": component["paths"],
        "dependencies": component.get("depends_on", []),
        "shared_owners": sorted(SHARED),
        "boundaries": component.get("seams"),
        "changed": section(sorted(set(files) & dirty.keys())),
        "cpp": section(impl),
        "rust": section(rust),
        "test_files": section(tests),
        "targets": section(targets),
        "external_headers": edges.most_common(args.limit),
        "assignments": section(
          [
            {"path": p, "owner": claims[p.casefold()]["owner"]}
            for p in files
            if p.casefold() in claims
          ]
        ),
        "prior_fixes": lookup(repo, [system], "")[: min(5, args.limit)],
      }
    )
  repo.counts["briefings"] += len(rows)
  repo.counts["briefing_ms"] += round((time.monotonic() - repo.started) * 1000)
  return {
    "head": repo.head,
    "systems": rows,
    "note": "Confirm current ownership and freeze original helpers before edits.",
  }


def usage(repo, args):
  record = {
    k: v
    for k, v in vars(args).items()
    if k
    in (
      "input_tokens",
      "output_tokens",
      "cached_tokens",
      "quota_left",
      "agent",
      "startup_seconds",
      "command_count",
      "repeated_commands",
      "file_reads",
      "repeated_reads",
    )
    and v is not None
  }
  require(
    record.keys() - {"agent"}, "Provide at least one measured usage value"
  )
  require(
    all(v >= 0 for k, v in record.items() if k != "agent"), "Negative usage"
  )
  require(record.get("quota_left", 0) <= 100, "Quota must be a percentage")
  for x, y in [
    ("cached_tokens", "input_tokens"),
    ("repeated_commands", "command_count"),
    ("repeated_reads", "file_reads"),
  ]:
    require(
      x not in record or y in record and record[x] <= record[y],
      f"{x} requires a corresponding {y}",
    )
  repo.journal("usage", record)
  return record


def metrics(repo):
  totals = Counter()
  calls = Counter()
  repeats = Counter()
  seconds = Counter()
  observed = Counter()
  quotas = []
  errors = 0
  reads = Counter()
  for row in repo.records("events"):
    cmd = row["command"]
    calls[cmd] += 1
    repeats[row["head"], row["request"]] += 1
    seconds[cmd] += row["seconds"]
    totals.update(row["counts"])
    reads.update(row.get("read_ids", []))
    errors += int(row["exit"] != 0)
  for row in repo.records("usage"):
    for k, v in row.items():
      if k == "quota_left":
        quotas.append({"time": row["time"], "remaining_percent": v})
      elif isinstance(v, (int, float)):
        observed[k] += v
  return {
    "commands": calls,
    "elapsed_seconds": {k: round(v, 3) for k, v in seconds.items()},
    "repeated_requests_same_head": sum(v - 1 for v in repeats.values()),
    "unsuccessful": errors,
    "same_file_content_read_again": sum(n - 1 for n in reads.values()),
    "instrumented_counts": totals,
    "reported_usage": dict(observed) or None,
    "last_reported_quota": quotas[-1] if quotas else None,
    "scope": "Local CLI invocations and explicitly reported measurements. Repetition can be intentional.",
  }
