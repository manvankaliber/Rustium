"""Shared file safety, checkout identity and coordination."""

from __future__ import annotations

import contextlib
import datetime
import fnmatch
import hashlib
import json
import os
import re
import stat
import subprocess
import tempfile
import time
import uuid
from collections import Counter
from functools import cached_property
from pathlib import Path, PureWindowsPath

CODE = (".rs", ".cc", ".cpp", ".mm", ".cxx", ".h", ".hpp", ".inc")
SHARED = {"net/http/http_util.cc", "net/BUILD.gn"}


def require(condition, message):
  if not condition:
    raise ValueError(message)


def now():
  return datetime.datetime.now(datetime.timezone.utc).isoformat()


def sha(data):
  return hashlib.sha256(data).hexdigest()


def digest(path):
  if not path.exists():
    return None
  with path.open("rb") as stream:
    return hashlib.file_digest(stream, "sha256").hexdigest()


def fingerprint(value):
  return sha(json.dumps(value, separators=(",", ":"), sort_keys=True).encode())


def read(path, default=None):
  if default is not None and not path.exists():
    return default
  return json.loads(path.read_bytes())


def atomic(path, data):
  path.parent.mkdir(parents=True, exist_ok=True)
  with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as out:
    tmp = Path(out.name)
    try:
      out.write(data)
    except BaseException:
      out.close()
      tmp.unlink(missing_ok=True)
      raise
  try:
    if path.is_file():
      tmp.chmod(stat.S_IMODE(path.stat().st_mode))
    os.replace(tmp, path)
  finally:
    tmp.unlink(missing_ok=True)


def save(path, value):
  atomic(path, (json.dumps(value, indent=2, sort_keys=True) + "\n").encode())


def safe(root, rel, prefix="net/"):
  """Reject dot components, alternate streams, symlinks and Windows junctions."""
  require(
    isinstance(rel, str)
    and rel.startswith(prefix)
    and not re.search(r'[\\:\x00-\x1f*?"<>|]', rel),
    f"Invalid relative path {rel!r}",
  )
  p = root
  for part in rel.split("/"):
    require(
      part
      and not part.endswith((" ", "."))
      and not (
        os.path.isreserved(part)
        if hasattr(os.path, "isreserved")
        else PureWindowsPath(part).is_reserved()
      ),
      f"Unsafe component in {rel!r}",
    )
    p = p / part
    try:
      info = p.lstat()
    except FileNotFoundError:
      continue
    require(
      not stat.S_ISLNK(info.st_mode)
      and not getattr(info, "st_file_attributes", 0) & 1024,
      f"Link or reparse point: {p}",
    )
  return p


def key(value):
  require(
    re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,95}", value)
    and ".." not in value,
    f"Bad identifier {value!r}",
  )
  return value


@contextlib.contextmanager
def lock(path):
  path.parent.mkdir(parents=True, exist_ok=True)
  with path.open("a+b") as f:
    f.seek(0)
    if os.name == "nt":
      import msvcrt

      msvcrt.locking(f.fileno(), msvcrt.LK_NBLCK, 1)
    else:
      import fcntl

      fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
    try:
      yield
    finally:
      if os.name == "nt":
        f.seek(0)
        msvcrt.locking(f.fileno(), msvcrt.LK_UNLCK, 1)
      else:
        fcntl.flock(f, fcntl.LOCK_UN)


@contextlib.contextmanager
def native(root):
  with lock(root.parent / ".rustium-native.lock"):
    if os.name == "nt":
      ps = (
        Path(os.environ["SystemRoot"])
        / "System32/WindowsPowerShell/v1.0/powershell.exe"
      )
      script = r"""$ErrorActionPreference='Stop'
            Get-CimInstance Win32_Process | Where-Object {
                $_.Name -match '^(gn|ninja|siso|autoninja|cl|clang|clang-cl|lld-link|link|rustc|cargo|msbuild|.*_(unittests?|perftests?|differential_tests))(\.exe)?$' -or
                $_.CommandLine -match '\bgclient(?:\.py|\.bat)?\b' -and $_.Name -match '^(pythonw?|vpython3?|cmd)(\.exe)?$'
            } | Select-Object ProcessId,Name"""
      busy = subprocess.check_output(
        [str(ps), "-NoProfile", "-NonInteractive", "-Command", script]
      )
    else:
      names = subprocess.check_output(["ps", "-eo", "comm="], text=True)
      busy = re.findall(
        r"^(?:ninja|gn|siso|rustc|cargo|clang|.*_(?:unittests|perftests))$",
        names,
        re.M,
      )
    require(not busy, f"Native job active: {busy}")
    yield


class Repo:
  def __init__(self, root, record=True):
    self.root = Path(root).resolve()
    self.record = record
    self.counts = Counter()
    self.reads = Counter()
    self.started = time.monotonic()
    self.run_id = uuid.uuid4().hex
    self.state = safe(self.root, ".scratch/rustium", "")
    require(
      Path(self.git("rev-parse", "--show-toplevel")).resolve() == self.root,
      "Use the checkout root",
    )
    self.head = self.git("rev-parse", "HEAD")
    if self.record:
      self.check_private()

  def git(self, *args):
    self.counts["git_calls"] += 1
    return subprocess.check_output(
      ["git", "--no-optional-locks", "-C", str(self.root), *args],
      encoding="utf-8",
    ).rstrip("\n")

  def data(self, path):
    buf = path.read_bytes()
    if self.record:
      self.reads[
        sha(str(path).encode() + b"\0" + hashlib.sha256(buf).digest())[:24]
      ] += 1
    self.counts["bytes_read"] += len(buf)
    return buf

  def check_private(self):
    require(
      not self.git("ls-files", "--", ".scratch/rustium"),
      "Private state is tracked",
    )
    require(
      self.git(
        "check-ignore", "--no-index", "--", ".scratch/rustium/events.jsonl"
      ),
      "Ignore .scratch/rustium before recording a run",
    )

  @cached_property
  def catalog(self):
    path = self.root / "docs/rust/net-migration-status.json"
    if not path.exists():
      return {
        "components": [{"id": "root", "paths": ["net/*"]}],
        "inventory": [],
      }
    return json.loads(self.data(path))

  @cached_property
  def systems(self):
    return {r["id"]: r for r in self.catalog["components"]}

  @cached_property
  def rows(self):
    return {r["path"]: r for r in self.catalog["inventory"]}

  def system(self, path):
    if path in self.rows:
      return self.rows[path]["component"]
    for name, row in self.systems.items():
      if name != "root" and any(
        fnmatch.fnmatchcase(path, p) for p in row["paths"]
      ):
        return name
    return "root"

  def status(self):
    raw = self.git(
      "status", "--porcelain=v1", "--no-renames", "-zuall", "--", "net"
    )
    return {r[3:]: r[:2] for r in raw.split("\0") if r}

  @cached_property
  def paths(self):
    raw = self.git(
      "ls-files",
      "-z",
      "--cached",
      "--others",
      "--exclude-standard",
      "--",
      "net",
    )
    return sorted(set(raw.split("\0")) - {""})

  def select(self, names, systems=(), paths=()):
    unknown = set(systems) - self.systems.keys()
    require(not unknown, f"Unknown systems: {sorted(unknown)}")
    return sorted(
      p
      for p in names
      if (not systems or self.system(p) in systems)
      and (
        not paths
        or any(p == q or p.startswith(q.rstrip("/") + "/") for q in paths)
      )
    )

  def identity(self):
    status = self.status()
    require(
      not any("U" in x or x in ("DD", "AA") for x in status.values()),
      "Unresolved Git paths",
    )
    return {
      "head": self.git("rev-parse", "HEAD"),
      "changes": {p: digest(safe(self.root, p)) for p in sorted(status)},
      "controls": {
        p: digest(self.root / p)
        for p in (
          ".gn",
          "BUILD.gn",
          "DEPS",
          "tools/ci/network-focus.json",
          "tools/ci/network-validation-inventory.json",
        )
      },
    }

  def journal(self, name, item):
    require(self.record, "This operation requires recording")
    with lock(self.state / "journal.lock"):
      with (self.state / (name + ".jsonl")).open("a", encoding="utf-8") as f:
        f.write(json.dumps(dict(item, time=now(), id=self.run_id)) + "\n")

  def records(self, name):
    path = self.state / (name + ".jsonl")
    if path.exists():
      with path.open(encoding="utf-8") as f:
        for line in f:
          if line.strip():
            yield json.loads(line)

  def event(self, args, code):
    if not self.record:
      return
    self.counts["file_reads"] = sum(self.reads.values())
    self.counts["repeated_reads"] = sum(v - 1 for v in self.reads.values())
    self.journal(
      "events",
      {
        "command": args.command,
        "read_ids": list(self.reads),
        "exit": code,
        "head": self.head,
        "request": fingerprint(vars(args)),
        "seconds": round(time.monotonic() - self.started, 3),
        "counts": dict(self.counts),
      },
    )
