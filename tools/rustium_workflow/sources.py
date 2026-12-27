"""Parse working sources and immutable Git blobs. Never compile the inspected code."""

from __future__ import annotations

import posixpath
import re
import subprocess
from collections import defaultdict
from functools import lru_cache

from .core import CODE, read, require, safe, save, sha

EDGE = {
  "cancellation": r"cancel|abort|disconnect|shutdown|timeout",
  "threading": r"thread|sequence|task.runner|mutex|race|concurrent|ioco?mp?let|iocp",
  "reentrancy": r"re_?ent(?:er|ran)|nested|recursive|callback|runloop",
  "lifetime": r"weak.?ptr|delete|destroy|destruct|lifetime|release|reset|after.free",
  "error": r"err_|error|fail|invalid|overflow|underflow|malformed|reject|out.of.range",
  "platform": r"buildflag|#if|cfg\(|windows|posix|android|linux|macos|ios\b|_win\b",
  "boundary": r"empty|null|zero|negative|maximum|limit|truncat|eof|partial|boundary|too.large",
}
EDGES = {k: re.compile(v, re.I) for k, v in EDGE.items()}
CPP_MACROS = re.compile(
  rb"\b(?:NET_EXPORT(?:_PRIVATE|_TEST)?|QUICHE_EXPORT|DISK_CACHE_EXPORT|LIFETIME_BOUND|"
  rb"NOINLINE|ALWAYS_INLINE|PRId64|PRIu64)\b|"
  rb"\b(?:COMPONENT_EXPORT|VALID_CONTEXT_REQUIRED|GUARDED_BY_CONTEXT|GUARDED_BY|"
  rb"EXCLUSIVE_LOCKS_REQUIRED|SEQUENCE_CHECKER|THREAD_CHECKER|STACK_ALLOCATED)\([^\n()]*\)"
)
TEST = re.compile(
  r"^(?:\w+_)?(?:TEST(?:_F|_P|_WITH_PARAM)?|TYPED_TEST(?:_P)?)$"
)
CACHE_VERSION = "7"


@lru_cache(maxsize=2)
def parser(rust):
  try:
    from tree_sitter import Language, Parser

    if rust:
      import tree_sitter_rust as language
    else:
      import tree_sitter_cpp as language
  except ImportError as e:
    raise ValueError(
      "Install the parser dependencies with python -m pip install -r "
      "tools/rustium_workflow/requirements.txt in a tooling environment"
    ) from e
  return Parser(Language(language.language()))


def text(node):
  return node.text.decode("utf-8", "replace") if node else ""


def field(node, name):
  return node.child_by_field_name(name)


def attr(node):
  parts = []
  node = node.prev_named_sibling
  while node and node.type in (
    "attribute_item",
    "line_comment",
    "block_comment",
  ):
    if node.type == "attribute_item":
      parts.append(text(node))
    node = node.prev_named_sibling
  return " ".join(parts)


def attribute(attrs, name, default):
  m = re.search(r"\b" + name + r'\s*=\s*"([^"]+)"', attrs)
  return m[1] if m else default


def compact(s):
  return re.sub(r"\s+", "", s)


def signature(n):
  params = field(n, "parameters")
  types = []
  for arg in params.named_children:
    if arg.type in ("parameter", "self_parameter"):
      types.append(compact(text(field(arg, "type") or arg)))
  return types + ["->" + (compact(text(field(n, "return_type"))) or "()")]


def analyze(path, data):
  rust = path.endswith(".rs")
  code = data if rust else CPP_MACROS.sub(lambda m: b" " * len(m[0]), data)
  if not rust:
    # GTest token-pastes a prefix onto cases such as 3gInitialRtt.
    code = re.sub(
      rb"(\bTEST(?:_P|_F)?\s*\(\s*\w+\s*,\s*)\d", lambda m: m[1] + b"_", code
    )
  tree = parser(rust).parse(code)
  lines = data.decode("utf-8", "replace").splitlines()
  out = {
    "sha": sha(data),
    "symbols": [],
    "fields": [],
    "field_owners": {},
    "modules": [],
    "imports": [],
    "includes": [],
    "bridges": [],
    "errors": [],
  }
  stack = [tree.root_node] if tree.root_node.has_error else []
  while stack:
    n = stack.pop()
    if n.is_missing or n.is_error:
      i = n.start_point.row
      out["errors"].append(
        [i + 1, n.type, lines[i].strip()[:140] if i < len(lines) else "EOF"]
      )
    stack.extend(c for c in n.children if c.has_error)

  def visit(n, scope=(), bridge=None, test_mod=False):
    kind = n.type
    at = n.start_point.row + 1
    if kind == "macro_invocation" and rust:
      # include! splices source at the call site. CXX header includes and
      # computed paths do not identify a literal Rust source file.
      match = re.fullmatch(r'include!\s*\(\s*"([^"]+\.rs)"\s*,?\s*\)', text(n))
      if match:
        out["includes"].append([at, match[1]])
      return
    if kind == "use_declaration":
      arg = field(n, "argument")
      if not arg:
        return
      module = text(field(arg, "path"))
      if arg.type == "scoped_use_list":
        names = field(arg, "list").named_children
      elif arg.type == "scoped_identifier":
        names = [field(arg, "name")]
      else:
        return
      for item in names:
        if item and item.type == "identifier":
          out["imports"].append([list(scope), module, text(item)])
      return
    if kind in (
      "comment",
      "attribute_item",
      "macro_definition",
      "macro_invocation",
      "preproc_def",
      "preproc_function_def",
    ):
      return
    if kind == "mod_item":
      name = text(field(n, "name"))
      attrs = attr(n)
      if not field(n, "body"):
        out["modules"].append(
          [at, name, attribute(attrs, "path", ""), list(scope)]
        )
        return
      if re.search(r"\bcxx::bridge\b", attrs):
        bridge = attribute(attrs, "namespace", "")
      test_mod |= name == "tests" or "cfg(test)" in compact(attrs)
      scope += (name,)
    elif kind in (
      "namespace_definition",
      "class_specifier",
      "struct_specifier",
      "impl_item",
      "trait_item",
    ):
      name = compact(text(field(n, "name") or field(n, "type")))
      if name:
        scope += (name,)
    elif kind == "field_declaration":
      d = field(n, "declarator")
      if d and d.type == "field_identifier":
        out["fields"].append(text(d))
        if scope:
          out["field_owners"][text(d)] = scope[-1]
      return
    elif kind == "foreign_mod_item" and bridge is not None:
      body = field(n, "body")
      if not body:
        return
      rust_export = bool(re.search(r'extern\s*"Rust"', text(n)[:50]))
      for fn in body.named_children:
        if fn.type != "function_signature_item":
          continue
        attrs = attr(fn)
        name = text(field(fn, "name"))
        out["bridges"].append(
          {
            "line": fn.start_point.row + 1,
            "rust": rust_export,
            "scope": list(scope[:-1]),
            "name": attribute(attrs, "rust_name", name),
            "export": attribute(attrs, "namespace", bridge)
            + "::"
            + attribute(attrs, "cxx_name", name),
            "signature": signature(fn),
          }
        )
      return
    elif kind in ("function_definition", "function_item"):
      body = field(n, "body")
      if not body:
        return
      trait = ""
      if rust:
        # Keep parity IDs stable. Duplicate checks also need the impl trait.
        parent = n.parent.parent
        if parent and parent.type == "impl_item":
          trait = compact(text(field(parent, "trait")))
        attrs = attr(n)
        name = text(field(n, "name"))
        test = bool(re.search(r"#\s*\[\s*(?:\w+::)*test(?:\s*\]|\()", attrs))
        sig = signature(n)
      else:
        d = field(n, "declarator")
        while d and d.type != "function_declarator":
          d = field(d, "declarator")
        if not d:
          return
        name = compact(text(field(d, "declarator")))
        test = bool(TEST.match(name))
        sig = [compact(text(d))]
        if test:
          params = field(d, "parameters")
          name = compact(
            data[params.start_byte : params.end_byte].decode("utf-8", "replace")
          )[1:-1].replace(",", ".")
      qualified = "::".join((*scope, name))
      raw = data[n.start_byte : n.end_byte]
      decoded = raw.decode("utf-8", "replace")
      tags = [
        edge for edge, pattern in EDGES.items() if pattern.search(decoded)
      ]
      if "platform" not in tags and (
        re.search(r"_(win|mac|posix|linux|android|ios)\.", path)
        or re.search(r"#if|cfg\(", "\n".join(lines[max(0, at - 4) : at - 1]))
      ):
        tags.append("platform")
      suffix = sha(repr(sig).encode())[:10]
      out["symbols"].append(
        {
          "id": f"{path}#{qualified}@{suffix}",
          "name": name,
          "scope": list(scope),
          "line": at,
          "end": n.end_point.row + 1,
          "signature": sig,
          "test": test,
          "helper": test_mod
          or bool(re.search(r"(?:test|fuzz|perf)(?:s|_support)?\.", path)),
          "edges": tags,
          "hash": sha(raw),
          "inside_bridge": bridge is not None,
          "trait": trait,
          "visible": rust and any(
            c.type == "visibility_modifier" and compact(text(c)) != "pub(self)"
            for c in n.named_children
          ),
        }
      )
      return
    for child in n.named_children:
      visit(child, scope, bridge, test_mod)

  visit(tree.root_node)
  seen = defaultdict(int)
  for symbol in out["symbols"]:
    uid = symbol["id"]
    seen[uid] += 1
    if seen[uid] > 1:
      symbol["id"] += "~" + str(seen[uid])
  return out


class Scanner:
  def __init__(self, repo, base):
    self.repo = repo
    self.base = repo.git(
      "rev-parse", "--verify", "--end-of-options", base + "^{commit}"
    )
    raw = repo.git("ls-tree", "-r", "-z", self.base, "--", "net")
    self.blobs = {}
    for record in raw.split("\0"):
      if not record:
        continue
      meta, path = record.split("\t", 1)
      if meta.startswith("100") and path.endswith(CODE):
        self.blobs[path] = meta.split()[-1]
    self.cache = repo.state / "analysis" / CACHE_VERSION
    self.present = {}
    self.originals = {}

  def cache_path(self, path, value):
    return self.cache / (sha((path + ":" + value).encode()) + ".json")

  def parse(self, path, buf, blob=None):
    value = blob or sha(buf)
    cache = self.cache_path(path, value)
    if path in self.originals and self.originals[path]["sha"] == value:
      self.repo.counts["identical_originals"] += 1
      return self.originals[path]
    if self.repo.record and cache.is_file():
      self.repo.counts["parser_cache_hits"] += 1
      return read(cache)
    self.repo.counts["parsed_files"] += 1
    out = analyze(path, buf)
    if self.repo.record:
      save(cache, out)
    return out

  def current(self, paths):
    result = {}
    for path in paths:
      if path not in self.present:
        src = safe(self.repo.root, path)
        if src.is_file():
          self.present[path] = self.parse(path, self.repo.data(src))
      if path in self.present:
        result[path] = self.present[path]
    return result

  def original(self, paths):
    names = sorted(set(paths) & self.blobs.keys())
    if not names:
      return {}
    result = {}
    with subprocess.Popen(
      ["git", "-C", str(self.repo.root), "cat-file", "--batch"],
      stdin=subprocess.PIPE,
      stdout=subprocess.PIPE,
    ) as proc:
      try:
        for p in names:
          oid = self.blobs[p]
          cache = self.cache_path(p, oid)
          if self.repo.record and cache.is_file():
            self.repo.counts["parser_cache_hits"] += 1
            result[p] = read(cache)
            continue
          proc.stdin.write((oid + "\n").encode())
          proc.stdin.flush()
          header = proc.stdout.readline().split()
          require(
            len(header) == 3 and header[1] == b"blob", f"Missing original {p}"
          )
          buf = proc.stdout.read(int(header[2]))
          require(proc.stdout.read(1) == b"\n", f"Short read {p}")
          result[p] = self.parse(p, buf, oid)
      finally:
        proc.stdin.close()
      require(proc.wait() == 0, "git cat-file failed")
    self.originals.update(result)
    return result

  def changed(self):
    names = set(self.repo.status())
    if self.base != self.repo.head:
      names.update(
        self.repo.git(
          "diff",
          "--name-only",
          "--no-renames",
          "-z",
          self.base,
          "HEAD",
          "--",
          "net",
        ).split("\0")
      )
    return {p for p in names if p}


def module_options(path, roots, name, explicit, scope):
  directory = posixpath.dirname(path)
  if explicit:
    return [posixpath.normpath(posixpath.join(directory, *scope, explicit))]
  base = directory if path in roots or path.endswith("/mod.rs") else path[:-3]
  prefix = posixpath.join(base, *scope, name)
  return [prefix + ".rs", prefix + "/mod.rs"]


def module_paths(path, row, roots):
  directory = posixpath.dirname(path)
  for line, filename in row["includes"]:
    yield line, [posixpath.normpath(posixpath.join(directory, filename))]
  for line, name, explicit, scope in row["modules"]:
    yield line, module_options(path, roots, name, explicit, scope)
