"""Hash-bound source deliveries. Review is the default, installation is explicit."""

from pathlib import Path

from .core import (
  CODE,
  SHARED,
  atomic,
  digest,
  fingerprint,
  key,
  lock,
  native,
  now,
  read,
  require,
  safe,
  save,
  sha,
)


def owned(repo, owner, system, paths, shared):
  key(owner)
  require(system in repo.systems, f"Unknown system {system}")
  require(
    paths and len(paths) == len(set(p.casefold() for p in paths)),
    "Empty or duplicate path list",
  )
  for p in paths:
    safe(repo.root, p)
    require(
      p.endswith(CODE + (".gn", ".gni")), f"Expected a Network source: {p}"
    )
    if p in SHARED or p.endswith((".gn", ".gni")) or system != repo.system(p):
      require(p in shared, f"Declare shared interface with --shared {p}")
  require(set(shared) <= set(paths), "Unassigned shared path")


def assignment(repo, args):
  require(repo.record, "Assignment requires recording")
  paths = list(args.path)
  if args.whole_system:
    paths.extend(
      p
      for p in repo.select(repo.paths, [args.system])
      if p.endswith(CODE)
      and p not in SHARED
      and p not in args.path
      and safe(repo.root, p).is_file()
    )
  shared = args.shared
  owned(repo, args.owner, args.system, paths, shared)
  require(set(args.dependency) <= repo.systems.keys(), "Unknown dependency")
  target = Path(args.out).resolve()
  require(
    not target.is_relative_to(repo.root / "net"),
    "Keep manifests outside Network sources",
  )
  require(not target.exists(), f"Already exists: {target}")
  manifest = {
    "schema": 1,
    "base": repo.head,
    "owner": args.owner,
    "system": args.system,
    "dependencies": args.dependency,
    "shared": shared,
    "files": {},
  }
  with lock(repo.state / "delivery.lock"):
    active = read(repo.state / "owners.json", {})
    for p in paths:
      old = active.get(p.casefold())
      require(
        not old or old["owner"] == args.owner, f"{p} already claimed by {old}"
      )
      manifest["files"][p] = digest(safe(repo.root, p))
      active[p.casefold()] = {
        "owner": args.owner,
        "system": args.system,
        "base": repo.head,
      }
    require(
      len({v["owner"] for v in active.values()}) <= 8,
      "Eight local worker slots already claimed",
    )
    save(target, manifest)
    save(repo.state / "owners.json", active)
  return manifest


def validate(repo, data):
  require(
    data["schema"] == 1 and data["base"] == repo.head,
    "Wrong manifest schema or base",
  )
  owned(
    repo, data["owner"], data["system"], list(data["files"]), data["shared"]
  )
  for system in data["dependencies"]:
    require(system in repo.systems, f"Unknown dependency {system}")


def package(repo, args):
  require(repo.record, "Delivery requires recording")
  data = read(Path(args.assignment))
  validate(repo, data)
  source = Path(args.source).resolve()
  target = Path(args.out).resolve()
  require(
    not target.is_relative_to(repo.root / "net"),
    "Keep proposals outside Network sources",
  )
  require(
    source.is_dir() and source != repo.root and not target.exists(),
    "Use a separate source directory and new destination",
  )
  require(
    set(args.delete) <= data["files"].keys(), "Deletion outside assignment"
  )
  files = {}
  buffers = {}
  for p, before in data["files"].items():
    src = safe(source, p)
    if p in args.delete:
      require(
        not src.exists() and before,
        f"Deletion requires explicit removal of {p} in proposal",
      )
      after = None
    elif src.is_file():
      buffers[p] = src.read_bytes()
      after = sha(buffers[p])
    else:
      continue  # Sparse submissions never imply deletion.
    if after != before:
      files[p] = {"before": before, "after": after}
  require(files, "No changes to deliver")
  data.update(
    files=files,
    shared=sorted(set(data["shared"]) & files.keys()),
    tests=args.tests,
  )
  data["delivery"] = fingerprint(data)
  for p, row in files.items():
    if row["after"]:
      atomic(safe(target, p), buffers[p])
  save(target / "delivery.json", data)
  return data


def prepare(repo, args):
  owners = read(repo.state / "owners.json", {})
  seen = set()
  changed = {}
  skipped = []
  deliveries = []
  for location in args.bundles:
    directory = Path(location).resolve()
    data = read(safe(directory, "delivery.json", ""))
    validate(repo, data)
    uid = data.pop("delivery")
    require(uid == fingerprint(data), "Altered manifest")
    require(
      not data["shared"] or args.accept_shared,
      f"Review shared paths: {data['shared']}",
    )
    deliveries.append(
      {
        "id": uid,
        "owner": data["owner"],
        "system": data["system"],
        "dependencies": data["dependencies"],
        "shared": data["shared"],
        "tests": data["tests"],
      }
    )
    for p, row in data["files"].items():
      canonical = p.casefold()
      require(canonical not in seen, f"Overlapping deliveries: {p}")
      seen.add(canonical)
      dest = safe(repo.root, p)
      current = digest(dest)
      if current == row["after"]:
        skipped.append(p)
        continue
      claim = owners.get(canonical)
      require(
        claim
        and (claim["owner"], claim["system"], claim["base"])
        == (data["owner"], data["system"], repo.head),
        f"Missing or conflicting claim: {p}",
      )
      require(current == row["before"], f"Destination drift: {p}")
      require(
        row["after"] or args.allow_delete, f"Deletion needs --allow-delete: {p}"
      )
      content = None
      if row["after"]:
        content = safe(directory, p).read_bytes()
        require(sha(content) == row["after"], f"Corrupt proposal: {p}")
        require(
          b"\0" not in content and content.endswith(b"\n"),
          f"Invalid source: {p}",
        )
        content.decode("utf-8")
      changed[p] = (current, content)
  return changed, {
    "deliveries": deliveries,
    "changed": sorted(changed),
    "unchanged": skipped,
  }


def install(repo, changes, report):
  journal = repo.state / "installations" / repo.run_id
  backup = {}
  for p, (before, _) in changes.items():
    src = safe(repo.root, p)
    data = src.read_bytes() if src.exists() else None
    require(
      (sha(data) if data is not None else None) == before,
      f"Destination drift: {p}",
    )
    backup[p] = data
    if data is not None:
      atomic(safe(journal, p), data)
  receipt = journal / "receipt.json"
  hashes = {
    p: {"before": b, "after": sha(buf) if buf is not None else None}
    for p, (b, buf) in changes.items()
  }
  save(
    receipt, dict(report, status="installing", base=repo.head, hashes=hashes)
  )
  applied = []
  try:
    for p, (before, buf) in changes.items():
      dest = safe(repo.root, p)
      require(digest(dest) == before, f"Destination drift: {p}")
      if buf is None:
        dest.unlink()
      else:
        atomic(dest, buf)
      applied.append(p)
    for p in applied:
      require(
        digest(safe(repo.root, p)) == hashes[p]["after"],
        f"Post-install drift: {p}",
      )
    save(
      receipt,
      dict(
        report, status="installed", base=repo.head, hashes=hashes, time=now()
      ),
    )
  except BaseException:
    conflicts = []
    for p in reversed(applied):
      dest = safe(repo.root, p)
      if digest(dest) != hashes[p]["after"]:
        conflicts.append(p)
      elif backup[p] is None:
        dest.unlink()
      else:
        atomic(dest, backup[p])
    save(
      receipt,
      dict(report, status="interrupted", hashes=hashes, conflicts=conflicts),
    )
    raise


def integrate(repo, args):
  require(len(args.bundles) <= 8, "Maximum eight pending deliveries")
  if not args.apply:
    return dict(prepare(repo, args)[1], applied=False)
  require(repo.record, "Installation requires recording")
  with native(repo.root), lock(repo.state / "delivery.lock"):
    require(repo.git("rev-parse", "HEAD") == repo.head, "HEAD moved")
    changes, report = prepare(repo, args)
    if changes:
      statuses = repo.status()
      require(
        all(statuses.get(p, " ")[0] in " ?" for p in changes),
        "Staged or unresolved destination",
      )
      install(repo, changes, report)
    return dict(
      report, applied=bool(changes), receipt=repo.run_id if changes else None
    )


def release(repo, args):
  require(repo.record, "Release requires recording")
  with lock(repo.state / "delivery.lock"):
    owners = read(repo.state / "owners.json", {})
    paths = [p for p, v in owners.items() if v["owner"] == args.owner]
    require(paths, "No matching local claims")
    save(
      repo.state / "owners.json",
      {p: v for p, v in owners.items() if p not in paths},
    )
    return {"owner": args.owner, "released": paths}
