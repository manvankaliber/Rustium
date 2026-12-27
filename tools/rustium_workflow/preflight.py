"""Static review of Network edits. A clean report is not a build result."""

import re
from collections import Counter, defaultdict

from .core import CODE, safe
from .gn import Graph
from .sources import Scanner, field, module_options, module_paths, parser


def canonical(types, receiver=""):
  return [
    re.sub(r"\w+::|<'\w+>|'\w+", "", t.replace("&mut", "&mut "))
    .replace("self", receiver)
    .replace("Self", receiver)
    for t in types
  ]


def imported_module(path, row, decl, rust, roots):
  """Resolve direct child imports, leaving ambiguous uses for review."""
  names = {
    mod.removeprefix("self::")
    for scope, mod, name in row["imports"]
    if scope == decl["scope"] and name == decl["name"]
  }
  if len(names) != 1:
    return None
  locations = [
    p
    for _, mod, explicit, scope in row["modules"]
    if scope == decl["scope"] and mod in names
    for p in module_options(path, roots, mod, explicit, scope)
    if p in rust
  ]
  return locations[0] if len(locations) == 1 else None


# A sentence ending in a comment must not become the receiver of the
# next line's assignment. Mask comments and literals without moving lines.
CPP_TRIVIA = re.compile(
  r"""//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\\n])*'""", re.S
)


def parameter_owner(tree, offset):
  """Recognize a direct member access on an explicitly typed parameter."""
  member = tree.root_node.descendant_for_byte_range(offset, offset + 1)
  access = member.parent
  if not access or access.type != "field_expression":
    return None
  receiver = field(access, "argument")
  if not receiver or receiver.type != "identifier":
    return None
  # Only trust the function parameter in the outer block. A nested
  # scope, lambda or control-flow initializer can shadow the same name.
  node = access
  while node and node.type not in ("compound_statement", "lambda_expression"):
    if node.type in (
      "if_statement", "for_statement", "for_range_loop",
      "while_statement", "switch_statement",
    ):
      return None
    node = node.parent
  if not node or node.type != "compound_statement":
    return None
  fn = node.parent
  if not fn or fn.type != "function_definition":
    return None
  parent = fn.parent
  while parent:
    if parent.type == "template_declaration":
      return None
    parent = parent.parent
  operator = field(access, "operator")
  if not operator or operator.type not in (".", "->"):
    return None
  declarator = field(fn, "declarator")
  while declarator and declarator.type != "function_declarator":
    declarator = field(declarator, "declarator")
  params = field(declarator, "parameters") if declarator else None
  if not params:
    return None
  for param in params.named_children:
    name = field(param, "declarator")
    kind = field(param, "type")
    if not name or not kind or kind.type != "type_identifier":
      continue
    if (name.type == "pointer_declarator") != (operator.type == "->"):
      continue
    if name.type in ("pointer_declarator", "reference_declarator"):
      name = name.named_children[-1] if name.named_children else None
    if name and name.type == "identifier" and name.text == receiver.text:
      return kind.text.decode("utf-8", "replace")
  return None


def stale_fields(scan, path, text, pattern, removed):
  if not pattern.search(text) and not re.search(r"(?:\.|->)\s*/[*/]", text):
    return
  code = CPP_TRIVIA.sub(lambda m: re.sub(r"[^\n]", " ", m[0]), text)
  headers = set(re.findall(r'(?m)^\s*#\s*include\s+"(net/[^"]+\.h)"', text))
  directory = path.rpartition("/")[0]
  nearby = {p for p in headers if p.rpartition("/")[0] == directory}
  tree = None
  live_owners = defaultdict(set)
  for match in pattern.finditer(code):
    field = match[1]
    for header, owner in removed[field]:
      if header not in headers:
        if directory != header.rpartition("/")[0]:
          continue
        # A same-named field in another header is not enough. Keep
        # inferred types and generic receivers visible for manual review.
        if owner and not re.search(r"\b" + re.escape(owner) + r"\b", code):
          if tree is None:
            tree = parser(False).parse(text.encode())
            for row in scan.current(sorted(nearby & scan.blobs.keys())).values():
              for name, declaring_type in row["field_owners"].items():
                live_owners[name].add(declaring_type)
          offset = len(text[:match.start(1)].encode())
          receiver = parameter_owner(tree, offset)
          if receiver and receiver in live_owners[field]:
            continue
      yield code.count("\n", 0, match.start(1)) + 1, field, header
      break


def run(repo, args):
  scan = Scanner(repo, args.base)
  graph = Graph(repo)
  selected = repo.select(
    set(repo.paths) | scan.blobs.keys() if args.all else scan.changed(),
    args.system,
    args.path,
  )
  names = {p for p in selected if p.endswith(CODE)}
  if any(p.endswith((".gn", ".gni")) for p in selected):
    names.update(
      repo.select(
        (p for p in repo.paths if p.endswith(".rs")), args.system, args.path
      )
    )
  findings = []

  def note(path, line, code, detail, level="error"):
    findings.append(
      dict(
        path=path,
        line=line,
        system=repo.system(path),
        code=code,
        detail=detail,
        level=level,
      )
    )

  before = scan.original(names)
  current = scan.current(sorted(names))
  for path, row in current.items():
    if not path.endswith(".rs"):
      for fn in row["symbols"]:
        if "~" in fn["id"].partition("@")[2]:
          note(
            path,
            fn["line"],
            "duplicate-cpp",
            fn["name"] + " repeats a definition, check conditional compilation",
            "review",
          )
    old = Counter((k, s) for _, k, s in before.get(path, {}).get("errors", []))
    for line, kind, excerpt in row["errors"]:
      if old[kind, excerpt] and not args.all:
        old[kind, excerpt] -= 1
        continue
      note(
        path,
        line,
        "parse",
        f"{kind} near {excerpt}",
        "error" if path.endswith(".rs") else "review",
      )
    if path not in graph.by_file and (
      path.endswith(".rs")
      or (path not in before and path.endswith((".cc", ".mm", ".cpp")))
    ):
      old_standalone = path in before and before[path]["sha"] == row["sha"]
      note(
        path,
        1,
        "gn-source",
        "No literal GN source registration found",
        "review" if old_standalone else "error",
      )
    if row["bridges"] and path not in graph.bindings:
      note(path, 1, "gn-cxx", "Bridge absent from literal cxx_bindings")
  roots = graph.roots
  rustfiles = {p for p in repo.paths if p.endswith(".rs")}
  rust = (
    scan.current(sorted(rustfiles))
    if any(p.endswith(".rs") for p in names)
    else {}
  )
  reachable = set()
  todo = list(roots)
  exports = defaultdict(list)
  for path, row in rust.items():
    implementations = defaultdict(list)
    for f in row["symbols"]:
      if f["inside_bridge"] and path in names:
        note(
          path,
          f["line"],
          "bridge-body",
          "Implementation belongs outside the bridge module",
        )
      scope = tuple(s.removeprefix("ffi::") for s in f["scope"])
      if f["trait"]:
        scope += (f["trait"],)
      implementations[scope, f["name"]].append(f)
    for decl in row["bridges"]:
      if not decl["rust"]:
        continue
      line = decl["signature"][0]
      receiver = ""
      if line.startswith("&") or line.startswith("Pin<&"):
        name = re.sub(r"^(?:Pin<)?&(?:mut)?|>$", "", line)
        if (tuple(decl["scope"] + [name]), decl["name"]) in implementations:
          receiver = name
      exports[receiver + "::" + decl["export"]].append((path, decl))
      scope = tuple(decl["scope"]) + ((receiver,) if receiver else ())
      candidates = implementations[scope, decl["name"]]
      source = None
      if not candidates and not receiver:
        source = imported_module(path, row, decl, rust, roots)
      if path not in names and source not in names:
        continue
      if source:
        candidates = [
          f for f in rust[source]["symbols"]
          if not f["scope"] and f["visible"] and f["name"] == decl["name"]
        ]
      if not candidates:
        body = repo.data(repo.root / path).decode("utf-8", "replace")
        if re.search(
          r"\buse\s+[^;]*\b" + re.escape(decl["name"]) + r"\b[^;]*;", body
        ):
          note(
            path,
            decl["line"],
            "bridge-import",
            decl["name"] + " uses an imported definition",
            "review",
          )
          continue
        note(
          path,
          decl["line"],
          "bridge-missing",
          decl["name"] + " needs a definition or imported binding",
          "review" if "self" in "".join(decl["signature"]) else "error",
        )
      elif not any(
        canonical(x["signature"], receiver) == canonical(decl["signature"])
        for x in candidates
      ):
        expected = canonical(decl["signature"])
        actual = canonical(candidates[0]["signature"], receiver)
        coercion = [s.replace("&mut ", "&") for s in expected] == actual
        note(
          path,
          decl["line"],
          "bridge-signature",
          f"{decl['name']} declares {decl['signature']}, found {candidates[0]['signature']}",
          "review" if coercion else "error",
        )
    for (_, name), items in implementations.items():
      if len(items) > 1 and path in names:
        note(
          path,
          items[1]["line"],
          "duplicate",
          f"Repeated {name}, check cfg and trait implementations",
          "review",
        )
  for export, items in exports.items():
    if len(items) > 1 and any(p in names for p, d in items):
      path, d = next((p, d) for p, d in items if p in names)
      note(
        path,
        d["line"],
        "duplicate-export",
        export
        + " also declared at "
        + ", ".join(f"{p}:{r['line']}" for p, r in items if r is not d),
        "review",
      )
  while todo and rust:
    p = todo.pop()
    if p in reachable:
      continue
    reachable.add(p)
    if p not in rust:
      if p in names or "net/BUILD.gn" in selected:
        note(p, 1, "missing-root", "GN crate root missing")
      continue
    for line, options in module_paths(p, rust[p], roots):
      matches = [x for x in options if x in rust]
      if p in names or any(x in names for x in options):
        if not matches:
          note(p, line, "missing-module", ", ".join(options))
        elif len(matches) > 1:
          note(p, line, "ambiguous-module", ", ".join(matches))
      todo.extend(matches)
  for path in sorted(names & rust.keys() - reachable):
    note(
      path,
      1,
      "unreachable-module",
      "No mod path from a known crate root",
      "review",
    )
  removed = {}
  for p, row in before.items():
    if p.endswith((".h", ".hpp")):
      for name in set(row["fields"]) - set(
        current.get(p, {}).get("fields", [])
      ):
        owner = row["field_owners"].get(name)
        removed.setdefault(name, []).append((p, owner))
  if removed:
    pattern = re.compile(
      r"(?:\.|->)\s*(" + "|".join(map(re.escape, removed)) + r")\b"
    )
    for p in repo.paths:
      if not p.endswith((".cc", ".h", ".mm")) or not re.search(
        "test|peer|mock", p
      ):
        continue
      src = safe(repo.root, p)
      if not src.is_file():
        continue
      text = repo.data(src).decode("utf-8", "replace")
      for line, name, header in stale_fields(scan, p, text, pattern, removed):
        note(
          p,
          line,
          "stale-field",
          f"Check {name} removed from {header}",
          "review",
        )
  for p in sorted(graph.by_file):
    if (
      p.startswith("net/")
      and (p in names or "net/BUILD.gn" in selected)
      and not safe(repo.root, p).is_file()
    ):
      note(
        p,
        1,
        "gn-missing",
        "Referenced file absent, check generated or conditional sources",
        "review",
      )
  findings.sort(key=lambda f: (f["level"], f["path"], f["line"], f["code"]))
  errors = sum(f["level"] == "error" for f in findings)
  return {
    "base": scan.base,
    "checked": len(names),
    "errors": errors,
    "review": len(findings) - errors,
    "findings": findings,
  }, int(bool(errors or (args.strict and findings)))
