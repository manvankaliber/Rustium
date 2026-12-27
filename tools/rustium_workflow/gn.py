"""Conservative source-to-target mapping. Evaluated Ninja labels win at execution."""

import posixpath
import re
from collections import defaultdict, deque

from .core import CODE, read, require, safe

RULE = re.compile(r'(?m)^\s*(\w+)\s*\(\s*(?:\w+\s*,\s*)?"([^"$]+)"\s*\)\s*\{')
LABEL = re.compile(r"^(?:net(?:/[\w.-]+)*:)?[\w.-]+$")


def blocks(text):
  text = re.sub(
    r'"(?:\\.|[^"\\])*"|#[^\n]*', lambda m: "" if m[0][0] == "#" else m[0], text
  )
  for m in RULE.finditer(text):
    depth = 1
    for token in re.finditer(r'"(?:\\.|[^"\\])*"|[{}]', text[m.end() :]):
      depth += {"{": 1, "}": -1}.get(token[0], 0)
      if not depth:
        yield m[1], m[2], text[m.end() : m.end() + token.start()]
        break


def relative(directory, p):
  return posixpath.normpath(
    p[2:] if p.startswith("//") else posixpath.join(directory, p)
  )


def label(value):
  clean = value.removeprefix("//")
  require(
    LABEL.fullmatch(clean) and ".." not in clean and not clean.startswith("-"),
    f"Bad Ninja label {value}",
  )
  return clean if ":" in clean else "net:" + clean


def ordinary(target):
  return not re.search(
    r"fuzz|sanitizer|(?:^|[_:])(?:asan|msan|tsan|ubsan)(?:_|$)", target, re.I
  )


class Graph:
  def __init__(self, repo):
    self.by_file = defaultdict(set)
    self.dependents = defaultdict(set)
    self.kinds = {}
    self.roots = set()
    self.units = {}
    self.bindings = set()
    self.files = defaultdict(set)
    for path in repo.paths:
      if not path.endswith(("/BUILD.gn", ".gni")):
        continue
      src = safe(repo.root, path)
      if not src.is_file():
        continue
      self.parse(posixpath.dirname(path), repo.data(src).decode("utf-8-sig"))
    self.inventory = {
      label(r["label"]): r
      for r in read(
        repo.root / "tools/ci/network-validation-inventory.json", {"cases": []}
      )["cases"]
      if r["label"].startswith("//net")
    }
    self.separate = set(
      read(
        repo.root / "tools/ci/network-focus.json",
        {"separate_configuration": {}},
      )["separate_configuration"]
    )

  def parse(self, directory, source):
    for kind, name, body in blocks(source):
      target = directory + ":" + name
      self.kinds[target] = kind
      # GN output paths live under gen/. A protobuf cc_include names an
      # include relative to the source root, not a local target source.
      inputs = re.sub(r"(?m)^\s*outputs\s*\+?=\s*\[[^\]]*\]", "", body)
      if kind == "buildflag_header":
        inputs = re.sub(r'\bheader\s*=\s*"[^"]*"', "", inputs)
      if kind == "proto_library":
        inputs = re.sub(r'\bcc_include\s*=\s*"[^"]*"', "", inputs)
      quoted = re.findall(r'"([^"$\n]+)"', inputs)
      for value in quoted:
        if value.endswith(CODE) and not value.startswith(("net/", "gen/")):
          path = relative(directory, value)
          self.by_file[path].add(target)
          self.files[target].add(path)
        elif value.startswith((":", "//net")):
          dependency = directory + value if value.startswith(":") else value[2:]
          if ":" not in dependency:
            dependency += ":" + posixpath.basename(dependency)
          self.dependents[dependency].add(target)
      # Feature flags can replace the default root with a reference probe.
      roots = {
        relative(directory, filename)
        for filename in re.findall(r'\bcrate_root\s*=\s*"([^"$]+)"', body)
      }
      self.roots.update(roots)
      for match in re.finditer(
        r"\bcxx_bindings\s*\+?=\s*(sources|\[[^\]]*\])", body
      ):
        if match[1] == "sources":
          self.bindings.update(self.files[target])
        else:
          if re.search(r"\bcrate_root\b", match[1]):
            self.bindings.update(roots)
          self.bindings.update(
            relative(directory, p) for p in re.findall(r'"([^"]+)"', match[1])
          )
      unit = re.search(r'\bunit_test_target\s*=\s*"([^"$]+)"', body)
      if unit:
        self.units[target] = directory + ":" + unit[1]
      elif re.search(r"\bbuild_native_rust_unit_tests\s*=\s*true", body):
        self.units[target] = target + "_unittests"

  def test(self, target):
    if not ordinary(target):
      return False
    if target.endswith("_perftests") and target not in self.inventory:
      return False
    return (
      target in self.inventory
      or target in self.units.values()
      or target.endswith(("_unittests", "_differential_tests"))
      or self.kinds.get(target) in ("test", "rust_unit_test")
    )

  def impacted(self, repo, paths, configured=()):
    direct = set()
    reasons = {}
    wide = False
    for path in paths:
      if path.endswith((".gn", ".gni")):
        wide = True
        continue
      if not path.endswith(CODE):
        continue
      targets = self.by_file.get(path) or set()
      direct.update(targets)
      if not targets:
        # The inventory may refer to a target removed since the original scan.
        old = repo.rows.get(path, {}).get("gn_lexical_targets", [])
        known = {value[2:] for value in old if value[2:] in self.kinds}
        direct.update(known)
        if not known:
          reasons[path] = "unresolved source, review GN membership"
    if wide:
      direct.update(self.units)
      direct.update(t for t in self.kinds if self.test(t))
      direct.update(self.inventory)
    todo = deque(direct)
    visited = set()
    tests = set()
    while todo:
      target = todo.popleft()
      if target in visited:
        continue
      visited.add(target)
      if self.test(target):
        tests.add(target)
      if target in self.units:
        tests.add(self.units[target])
      todo.extend(self.dependents[target])
    if (direct or wide or reasons) and (
      "net:net_unittests" in self.kinds or "net:net_unittests" in self.inventory
    ):
      tests.add("net:net_unittests")
    consumers = {
      t
      for t in visited
      if self.kinds.get(t) == "executable"
      and t in configured
      and "perftest" not in t
    }
    return {t for t in tests | direct | consumers if ordinary(t)}, reasons
