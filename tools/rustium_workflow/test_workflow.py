"""Exercise the CLI against small disposable repositories. Never launch Ninja or net tests."""

import contextlib
import io
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from rustium_workflow import cli, core, delivery, runner, sources
from rustium_workflow.core import digest, read, save

GN = """
rust_static_library("dns_rust") {
  crate_root = "dns/lib.rs"
  sources = [ crate_root, "dns/cache.rs" ]
  cxx_bindings = [ crate_root ]
  build_native_rust_unit_tests = true
  unit_test_target = "dns_rust_unittests"
}
source_set("net") {
  sources = [ "dns/cache.cc", "dns/cache.h" ]
  deps = [ ":dns_rust" ]
}
target(_test_target_type, "net_unittests") {
  sources = [ "dns/cache_unittest.cc" ]
  deps = [ ":net" ]
}
test("net_fuzztests") { deps = [ ":net" ] }
executable("posix_only") { deps = [ ":net" ] }
"""
RUST = """mod cache;
#[cxx::bridge(namespace="net")]
mod ffi {
    extern "Rust" {
        fn lookup(count: u32) -> u32;
        type State;
        fn cancel(self: &mut State, id: u32);
    }
}
struct State;
impl State { fn cancel(&mut self, id: u32) {} }
fn lookup(count: u32) -> u32 { count }
#[test] fn cancels() {}
"""


class Fixture(unittest.TestCase):
  def setUp(self):
    temp = tempfile.TemporaryDirectory()
    self.addCleanup(temp.cleanup)
    self.top = Path(temp.name)
    self.root = self.top / "checkout"
    self.root.mkdir()
    self.git("init", "-q")
    self.git("config", "user.name", "Workflow test")
    self.git("config", "user.email", "fixture@example.invalid")
    self.git("config", "core.autocrlf", "false")
    self.git("config", "commit.gpgsign", "false")
    self.git("config", "core.hooksPath", str(self.top / "no-hooks"))
    self.file(".gitignore", "/.scratch\n/out\n")
    self.file("net/BUILD.gn", GN)
    self.file("net/dns/cache.cc", "void Cancel(){ /* callback shutdown */ }\n")
    self.file("net/dns/cache.h", "struct Cache {int pending_;};\n")
    self.file(
      "net/dns/cache_unittest.cc",
      "TEST_F(CacheTest, Cancels) { cache.pending_ = 0; }\n",
    )
    self.file("net/dns/lib.rs", RUST)
    self.file("net/dns/cache.rs", "pub fn read() {}\n")
    save(
      self.root / "docs/rust/net-migration-status.json",
      {
        "components": [
          {"id": "dns", "paths": ["net/dns/*"]},
          {"id": "quic", "paths": ["net/quic/*"]},
          {"id": "root", "paths": ["net/*"]},
        ],
        "inventory": [],
      },
    )
    self.git("add", "--", ".")
    self.git("commit", "-qm", "Original")
    self.head = self.git("rev-parse", "HEAD")
    self.state = self.root / ".scratch/rustium"
    self.out = self.output("normal")
    for module in (cli, runner, delivery):
      p = patch.object(module, "native", lambda _: contextlib.nullcontext())
      p.start()
      self.addCleanup(p.stop)

  def git(self, *args):
    return subprocess.check_output(
      ["git", "-C", str(self.root), *args], text=True
    ).strip()

  def file(self, name, body):
    path = self.root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(body, encoding="utf-8", newline="\n")
    return path

  def output(self, name, extra=""):
    prefix = "out/" + name + "/"
    self.file(prefix + "args.gn", "is_debug=false\n" + extra)
    self.file(
      prefix + "build.ninja",
      "pool build_toolchain_link_pool\n  depth = 1\n"
      "build net$:net_unittests: phony ./net_unittests.exe\n"
      "build net$:dns_rust_unittests: phony ./dns_rust_unittests.exe\n",
    )
    for marker in (".ninja_log", ".ninja_deps"):
      self.file(prefix + marker, "existing")
    return self.root / prefix

  def call(self, *args, code=0, record=True):
    stdout, stderr = io.StringIO(), io.StringIO()
    argv = ["--json", "--root", str(self.root)]
    if not record:
      argv.append("--no-record")
    with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
      result = cli.main(argv + list(map(str, args)))
    self.assertEqual(result, code, stderr.getvalue() + stdout.getvalue()[:500])
    return (
      json.loads(stdout.getvalue()) if stdout.getvalue() else stderr.getvalue()
    )

  def test_committed_checkpoint_and_scope_drift(self):
    receipt = self.state / "checkpoint.json"
    self.call("checkpoint", "--out", "out/normal", "--status", "committed")
    before = read(receipt)
    self.assertTrue(before["clean"])
    self.assertEqual(before["sha256"], {})
    self.call("resume")
    self.file("net/dns/new.rs", "fn new() {}\n")
    self.call("resume", code=1)
    self.call("checkpoint", "--out", "out/normal", "--status", "pending")
    self.assertFalse(read(receipt)["clean"])
    prior = list((self.state / "checkpoints").glob("*-prior.json"))
    self.assertEqual([read(p) for p in prior], [before])
    self.call("resume")
    # Old receipts with no hashes must not silently become clean snapshots.
    del before["clean"]
    save(receipt, before)
    self.assertIn("Unexpected checkpoint scope", self.call("resume", code=2))

  def test_resume_and_argument_drift(self):
    self.assertIn("No saved", self.call("resume", record=False)["snapshot"])
    self.assertFalse(self.state.exists())
    self.file("net/dns/new.rs", "fn new() {}\n")
    self.call("checkpoint", "--out", "out/normal", "--status", "pending")
    self.call("resume")
    self.file("out/normal/args.gn", "is_debug=true\n")
    self.call("resume", code=1)
    self.file("net/dns/new.rs", "fn different() {}\n")
    data = self.call("resume", code=1)
    self.assertIn("changed hashes", " ".join(data["snapshot"]))
    self.file("out/normal/.ninja_log", "")
    self.assertIn("markers", " ".join(self.call("resume", code=1)["snapshot"]))

  def test_boundaries(self):
    for p in (
      "net/../other",
      "net/c:x",
      "/net/aa",
      "net/x\\z",
      "net/.",
      "net/con",
      "net/b./z",
      "net//z",
    ):
      with self.assertRaises(ValueError, msg=p):
        core.safe(self.root, p)
    self.assertIn("Unknown", self.call("inspect", "bogus", code=2))
    self.assertIn(
      "requires recording", self.call("release", "a", record=False, code=2)
    )

  def test_empty_and_changed_preflight(self):
    self.assertFalse(self.call("preflight", "--all")["findings"])
    self.file(
      "net/dns/lib.rs",
      RUST.replace("mod cache;", "mod ghost;").replace(
        "lookup(count: u32) -> u32 {", "lookup(count: i64) -> u32 {"
      ),
    )
    self.file("net/dns/cache.h", "struct Cache {};\n")
    self.file("net/dns/orphan.rs", "fn oops( {}\n")
    self.file(
      "net/dns/cache.rs",
      '#[cxx::bridge(namespace="net")] mod ffi { extern "Rust" { fn lookup(count:u32)->u32; } }\n',
    )
    rows = self.call("preflight", code=1)["findings"]
    codes = {row["code"] for row in rows}
    self.assertTrue(
      {
        "gn-source",
        "parse",
        "bridge-signature",
        "stale-field",
        "missing-module",
        "duplicate-export",
        "gn-cxx",
        "bridge-missing",
      }
      <= codes,
      codes,
    )

  def test_conditional_roots_includes_and_gn_outputs(self):
    self.file(
      "net/BUILD.gn",
      GN.replace(
        '  cxx_bindings = [ crate_root ]',
        """  if (probe) {
    crate_root = "dns/probe.rs"
    sources += [ "dns/probe.rs" ]
  }
  cxx_bindings = [ crate_root ]""",
      ) + """
buildflag_header("flags") {
  header = "generated.h"
}
grit("data") {
  outputs = [ "generated/data.h" ]
}
proto_library("wire") {
  cc_include = "base/component_export.h"
}
rust_unit_test("standalone") {
  crate_root = "dns/checks.rs"
  sources = [ crate_root, "dns/cases.rs" ]
}
""",
    )
    self.file("net/dns/probe.rs", 'include!("cache.rs");\n')
    self.file("net/dns/checks.rs", '#[cfg(test)]\ninclude!("cases.rs");\n')
    self.file("net/dns/cases.rs", "#[test] fn runs() {}\n")
    self.assertFalse(self.call("preflight", "--all", "--strict")["findings"])
    self.file("net/dns/checks.rs", 'include!("misspelled.rs");\n')
    (self.root / "net/dns/probe.rs").unlink()
    codes = {
      x["code"] for x in self.call("preflight", "--all", code=1)["findings"]
    }
    self.assertTrue(
      {"missing-module", "unreachable-module", "missing-root", "gn-missing"}
      <= codes
    )

  def test_imported_bridge_checks_the_implementation_signature(self):
    src = RUST.replace(
      "fn lookup(count: u32) -> u32 { count }", "use cache::{lookup, read};"
    )
    self.file("net/dns/lib.rs", src)
    self.file(
      "net/dns/cache.rs", "pub fn lookup(n: u32) -> u32 { n }\npub fn read() {}"
    )
    self.assertFalse(self.call("preflight", "--all", "--strict")["findings"])
    self.git("commit", "-qam", "Valid import")
    self.file("net/dns/cache.rs", "pub fn lookup(n: u64) -> u32 { n as u32 }")
    rows = self.call("preflight", code=1)["findings"]
    self.assertEqual(["bridge-signature"], [r["code"] for r in rows])
    self.file(
      "net/dns/lib.rs", src.replace("cache::{lookup, read}", "foreign::lookup")
    )
    rows = self.call("preflight", "--all", "--strict", code=1)["findings"]
    self.assertEqual(["bridge-import"], [r["code"] for r in rows])

  def test_trait_impls_do_not_hide_same_trait_duplicates(self):
    source = """
struct Item;
trait A { fn len(&self); }
trait B { fn len(&self); }
impl A for Item { fn len(&self) {} }
impl B for Item { fn len(&self) {} }
"""
    self.file("net/dns/cache.rs", source)
    self.assertFalse(self.call("preflight", "--strict")["findings"])
    methods = sources.analyze("item.rs", source.encode())["symbols"]
    self.assertEqual(["Item"], methods[0]["scope"])
    self.assertEqual(["A", "B"], [method["trait"] for method in methods])
    self.file(
      "net/dns/cache.rs", source + "impl A for Item { fn len(&self) {} }"
    )
    rows = self.call("preflight", "--strict", code=1)["findings"]
    self.assertEqual(["duplicate"], [r["code"] for r in rows])

  def test_stale_fields_distinguish_comments_and_other_owners(self):
    self.file("net/dns/other.h", "struct Other { int pending_; };")
    self.git("add", "net/dns/other.h")
    self.git("commit", "-qm", "Second owner")
    self.file("net/dns/cache.h", "struct Cache {};")
    body = """#include "net/dns/other.h"
// Finished.
pending_ = 1;
/* old->pending_ */
auto text = "cache.pending_";
void Check(Other& other) { other.pending_ = 2; }
"""
    self.file("net/dns/cache_unittest.cc", body)
    self.assertFalse(self.call("preflight", "--strict")["findings"])
    for prefix in ['#include "net/dns/cache.h"', "class Cache;"]:
      self.file(
        "net/dns/cache_unittest.cc",
        prefix + '\n#include "net/dns/other.h"\ncache->\n  pending_ = 3;\n',
      )
      rows = self.call("preflight", "--strict", code=1)["findings"]
      self.assertEqual(
        [("stale-field", 4)], [(r["code"], r["line"]) for r in rows]
      )

  def test_unrelated_header_cannot_clear_unresolved_field_access(self):
    self.file("net/dns/other.h", "struct Other { int pending_; };")
    self.git("add", "net/dns/other.h")
    self.git("commit", "-qm", "Second owner")
    self.file("net/dns/cache.h", "struct Cache {};")
    body = """#include "net/dns/other.h"
void Known(Other* item) { item->pending_ = 0; }
void Inferred() { auto& item = GetCache(); item.pending_ = 0; }
template<class T> void Generic(T& item) { item.pending_ = 0; }
void Shadow(Other& item) {
  { auto& item = GetCache(); item.pending_ = 0; }
}
void Different(Other& item) { GetCache().pending_ = 0; }
template<class Other> void Masked(Other& item) { item.pending_ = 0; }
void Proxy(Other& item) { item->pending_ = 0; }
void Local(Other& item) {
  if (auto& item = GetCache(); item.pending_) {}
}
"""
    self.file("net/dns/cache_unittest.cc", body)
    rows = self.call("preflight", "--strict", code=1)["findings"]
    self.assertEqual([3, 4, 6, 8, 9, 10, 12], [r["line"] for r in rows])
    self.assertTrue(all(r["code"] == "stale-field" for r in rows))

  def test_stale_field_with_intervening_comment(self):
    self.file("net/dns/cache.h", "struct Cache {};")
    self.file(
      "net/dns/cache_unittest.cc",
      'void F(Cache* c) { c->/* saved state */pending_ = 0; }',
    )
    rows = self.call("preflight", "--strict", code=1)["findings"]
    self.assertEqual([("stale-field", 1)], [(r["code"], r["line"]) for r in rows])

  def test_previous_revision_and_cache(self):
    self.file(
      "net/dns/lib.rs",
      RUST.replace("fn lookup(count: u32) -> u32 { count }", ""),
    )
    self.git("commit", "-qam", "broken")
    self.assertEqual(self.call("preflight")["checked"], 0)
    self.call("preflight", "--base", self.head, code=1)
    self.call("preflight", "--base", self.head, code=1)
    self.assertGreater(
      self.call("metrics")["instrumented_counts"]["parser_cache_hits"], 0
    )

  def test_gtest_edges_and_overloads(self):
    result = sources.analyze(
      "net/dns/a.cc",
      b"TEST_P(Dns, 3gTimeout){ Cancel(); }\nint F(int x){return x;} int F(){return 0;}",
    )
    self.assertEqual(result["symbols"][0]["name"], "Dns.3gTimeout")
    self.assertIn("cancellation", result["symbols"][0]["edges"])
    self.assertEqual(len({f["id"] for f in result["symbols"]}), 3)
    self.assertFalse(result["errors"])

  def test_mapping_and_stale_evidence(self):
    self.file("net/dns/cache.cc", "// retired\n")
    mapping = self.top / "ledger.json"
    report = self.call("parity", "--system", "dns", "--template", mapping)
    ledger = read(mapping)
    self.assertEqual(len(ledger["mappings"]), 2)
    rust = {row["name"]: row["id"] for row in report["rust"]}
    for row in ledger["mappings"].values():
      row.update(
        rust=[rust["lookup"]],
        ownership="retired",
        review="independent review",
        tests={
          rust["cancels"]: {
            "target": "net:dns_rust_unittests",
            "case": "cancels",
          }
        },
      )
      for tag in row["edges"]:
        row["edges"][tag] = [rust["cancels"]]
    ledger["runs"] = ["test", "build"]
    for name, task in (
      (
        "test",
        dict(phase="test", target="net:dns_rust_unittests", passed=["cancels"]),
      ),
      ("build", dict(phase="build", targets=["net:dns_rust_unittests"])),
    ):
      log = self.file(
        f".scratch/rustium/runs/{name}/verified.log", "fixture evidence"
      )
      save(
        self.state / "runs" / name / "result.json",
        dict(
          id=name,
          phase=name,
          build="build",
          source=ledger["source"],
          stable=True,
          passed=True,
          tasks=[
            dict(task, status="passed", log=log.name, log_sha256=digest(log))
          ],
        ),
      )
    save(mapping, ledger)
    data = self.call("progress", "--mapping", mapping, "--strict")
    self.assertEqual(data["systems"]["dns"]["retired"], 1)
    self.assertEqual(data["systems"]["dns"]["test_verified"], 1)
    self.file(".scratch/rustium/runs/test/verified.log", "changed")
    self.assertIn(
      "evidence", self.call("progress", "--mapping", mapping, code=2)
    )
    self.file("net/dns/new.cc", "void Unrelated(){}\n")
    data = self.call("progress", "--mapping", mapping, "--strict", code=1)
    self.assertEqual(data["systems"]["dns"]["stale"], 2)
    self.assertEqual(data["systems"]["dns"]["new_cpp_signatures"], 1)

  def bundle(self, files, owner="worker", suffix="a", shared=(), deleted=()):
    assign = self.top / (suffix + ".json")
    options = []
    for name in files:
      options.extend(["--path", name])
    for name in shared:
      options.extend(["--shared", name])
    self.call("assign", owner, "dns", "--out", assign, *options)
    source = self.top / ("proposal" + suffix)
    source.mkdir()
    for path, body in files.items():
      if path not in deleted:
        p = source / path
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(body)
    dest = self.top / ("bundle" + suffix)
    delete = [s for p in deleted for s in ("--delete", p)]
    self.call(
      "deliver",
      assign,
      "--out",
      dest,
      "--source",
      source,
      "--tests",
      "pending",
      *delete,
    )
    return dest

  def test_whole_system_assignment(self):
    dest = self.top / "assignment.json"
    self.file("net/quic/other.cc", "void F(){}\n")
    self.call(
      "assign",
      "owner",
      "dns",
      "--whole-system",
      "--path",
      "net/dns/new.rs",
      "--out",
      dest,
    )
    paths = read(dest)["files"]
    self.assertIsNone(paths["net/dns/new.rs"])
    self.assertIn("net/dns/cache_unittest.cc", paths)
    self.assertNotIn("net/quic/other.cc", paths)
    self.assertNotIn("net/BUILD.gn", paths)

  def test_sparse_repeat_install(self):
    p = "net/dns/cache.cc"
    new = "net/dns/b.rs"
    bundle = self.bundle({p: b"// new\n", new: b"fn b(){}\n"})
    before = digest(self.root / p)
    self.assertFalse(self.call("integrate", bundle)["applied"])
    self.assertEqual(before, digest(self.root / p))
    result = self.call("integrate", bundle, "--apply")
    self.assertEqual((self.root / p).read_bytes(), b"// new\n")
    self.assertEqual(
      digest(self.state / "installations" / result["receipt"] / p), before
    )
    self.assertFalse(self.call("integrate", bundle, "--apply")["applied"])
    self.assertEqual(self.call("release", "worker")["released"], [new, p])

  def test_corruption_overlap_and_drift(self):
    p = "net/dns/cache.cc"
    bundle = self.bundle({p: b"// new\n"})
    self.call(
      "assign", "other", "dns", "--path", p, "--out", self.top / "other", code=2
    )
    self.call("integrate", bundle, bundle, code=2)
    (bundle / p).write_bytes(b"// tampered\n")
    self.assertIn("Corrupt", self.call("integrate", bundle, "--apply", code=2))
    self.file(p, "// independent edit\n")
    self.assertIn("drift", self.call("integrate", bundle, "--apply", code=2))
    self.assertEqual((self.root / p).read_text(), "// independent edit\n")

  def test_shared_and_delete_gate(self):
    p = "net/BUILD.gn"
    self.call(
      "assign", "other", "dns", "--path", p, "--out", self.top / "bad", code=2
    )
    bundle = self.bundle({p: b"// gn\n"}, shared=[p])
    self.call("integrate", bundle, code=2)
    self.call("integrate", bundle, "--accept-shared")
    q = "net/dns/cache.h"
    delete = self.bundle({q: None}, suffix="del", deleted=[q])
    self.call("integrate", delete, "--apply", code=2)
    self.call("integrate", delete, "--apply", "--allow-delete")
    self.assertFalse((self.root / q).exists())

  def test_rollback(self):
    a, b = "net/dns/cache.cc", "net/dns/cache.h"
    bundle = self.bundle({a: b"// updated\n", b: b"// updated\n"})
    original = digest(self.root / a)

    def fail_second(p, data):
      if p == self.root / b:
        raise OSError("failure")
      core.atomic(p, data)

    with patch.object(delivery, "atomic", side_effect=fail_second):
      self.call("integrate", bundle, "--apply", code=2)
    self.assertEqual(digest(self.root / a), original)

  def test_plan_and_deferred_campaigns(self):
    self.file("net/dns/cache.rs", "pub fn change() {}\n")
    info = self.call("build", "--out", "out/normal")
    ordinary = info["groups"]["ordinary"]
    self.assertEqual(
      ordinary["tests"], ["net:dns_rust_unittests", "net:net_unittests"]
    )
    self.assertNotIn("net:posix_only", ordinary["targets"])
    self.assertNotIn("net:net_fuzztests", ordinary["targets"])
    self.call("plan", "--target", "net:bad/target", code=2)
    self.call("plan", "--target", "net:net_fuzztests", code=2)
    self.output("quic", "enable_quic_proxy_support=true\n")
    self.call("plan", "--out", "out/quic", code=2)
    groups = self.call(
      "plan",
      "--out",
      "out/normal",
      "--quic-out",
      "out/quic",
      "--target",
      "//net:connection_jobs_upper_rust_jobs_perftests",
      "--target",
      "net_unittests",
      "--target",
      "net:net_unittests",
    )["groups"]
    self.assertEqual(len(groups), 2)
    self.assertEqual(len(groups["ordinary"]["targets"]), 1)
    self.file(
      "out/normal/build.ninja", "pool build_toolchain_link_pool\n  depth = 2\n"
    )
    self.call("plan", "--out", "out/normal", code=2)

  def test_failed_or_unproven_tests(self):
    log = self.file(
      "out/suite.log",
      "test result: ok. 0 passed; 0 failed; 0 ignored; 0 filtered out;\n",
    )
    summary = self.root / "out/results.json"
    save(
      summary, {"per_iteration_data": [{"Test.Bad": [{"status": "SKIPPED"}]}]}
    )
    for mode in ("rust", "differential", "gtest"):
      with self.assertRaises(ValueError):
        runner.results(mode, log, summary, {}, self.root)
    log.write_text('{"case":"a","verified":true}\n')
    case = {
      "completion": {
        "method": "json-cases",
        "key": "case",
        "verified_required": True,
      },
      "case_ids": ["a"],
      "expected_workloads": 1,
    }
    self.assertEqual(
      runner.results("workload", log, summary, case, self.root)["workloads"], 1
    )
    case["case_ids"] = ["b"]
    with self.assertRaises(ValueError):
      runner.results("workload", log, summary, case, self.root)

  def test_build_and_test_receipts(self):
    self.file("third_party/ninja/ninja.exe", "fixture")
    self.file("out/normal/net_unittests.exe", "fixture")
    calls = []

    def fake(repo, cmd, env, log):
      calls.append(cmd)
      log.write_text("[1/1] CXX x.obj\n")
      for flag in cmd:
        if flag.startswith("--test-launcher-summary-output="):
          save(
            Path(flag.split("=", 1)[1]),
            {"per_iteration_data": [{"Dns.Cancel": [{"status": "SUCCESS"}]}]},
          )
      return dict(log=log.name, seconds=1, exit=0, status="passed")

    with (
      patch.object(runner, "check_run"),
      patch.object(runner, "invoke", side_effect=fake),
    ):
      built = self.call(
        "build", "--target", "net_unittests", "--out", "out/normal", "--execute"
      )
      self.assertTrue(built["passed"])
      self.call("test", "--built", built["run"])
      self.assertEqual(len(calls), 1)
      ran = self.call("test", "--built", built["run"], "--execute")
      self.assertEqual(
        read(Path(ran["receipt"]))["tasks"][0]["passed"], ["Dns.Cancel"]
      )
      self.file("out/normal/net_unittests.exe", "changed")
      self.call("test", "--built", built["run"], "--execute", code=2)
      self.file("net/dns/cache.rs", "// changed\n")
      self.call("test", "--built", built["run"], "--execute", code=2)
      self.assertEqual(len(calls), 2)

  def test_diagnostics_and_repairs(self):
    log = self.file(
      "out/log.txt",
      "[1/8] CXX x.obj\nFAILED: dns.obj\n../../net/dns/cache.cc:12:8: error: unknown name\n"
      "C:\\src\\net\\dns\\cache.cc(42,1): error: unknown name\nerror[E0308]: mismatched types\n"
      " --> ../../net/dns/cache.rs:14:2\nerror: aborting due to 1 previous error\n"
      "net/dns/cache.cc(10): error C2143: missing token\n",
    )
    self.call(
      "remember",
      "dns",
      "--pattern",
      "E0308",
      "--fix",
      "check bridge return types",
      "--evidence",
      log,
    )
    result = self.call("diagnose", log)
    self.assertEqual(
      (result["groups"], result["diagnostics"], result["compilations"]),
      (3, 4, 1),
    )
    self.assertEqual(
      result["likely_causes"][1]["hints"], ["check bridge return types"]
    )
    self.assertEqual(
      self.call("inspect", "dns")["systems"][0]["prior_fixes"][0]["pattern"],
      "E0308",
    )
    log.write_text("changed")
    self.assertFalse(self.call("lookup", "E0308")[0]["evidence_intact"])

  def test_compilation_counts_survive_log_compaction(self):
    self.file(
      "out/normal/.ninja_log",
      "# ninja log v6\n1\t2\t3\tobj/a.obj\t11\n2\t3\t4\tobj/a.obj\t12\n2\t4\t5\tobj/z.exe\t13\n",
    )
    outputs = runner.compiled_outputs(self.out)
    self.assertEqual(list(outputs), [b"obj/a.obj"])
    self.assertEqual(outputs[b"obj/a.obj"][-1], b"12")

  def test_reference_isolation(self):
    self.output("probe", "rustium_reference_probe=true\n")
    result = self.call(
      "plan", "--reference-out", "out/probe", "--target", "dns_reference_probe"
    )
    self.assertEqual(list(result["groups"]), ["reference"])
    self.call("plan", "--reference-out", "out/normal", code=2)

  def test_unsafe_bundle_and_staged_destination(self):
    p = "net/dns/cache.cc"
    bundle = self.bundle({p: b"// update\n"})
    manifest = read(bundle / "delivery.json")
    manifest["files"]["net/../AGENTS.md"] = manifest["files"][p]
    save(bundle / "delivery.json", manifest)
    self.assertIn(
      "Unsafe component", self.call("integrate", bundle, "--apply", code=2)
    )
    self.file(p, "// staged\n")
    self.git("add", p)
    self.file(p, "void Cancel(){ /* callback shutdown */ }\n")
    bundle = self.bundle({p: b"// update\n"}, suffix="next")
    self.assertIn("Staged", self.call("integrate", bundle, "--apply", code=2))

  def test_duplicate_and_bridge_body(self):
    self.file("net/dns/cache.cc", "void F() {}\nvoid F() {}\n")
    self.file(
      "net/dns/lib.rs", RUST.replace('mod ffi {', 'mod ffi { fn invalid() {}')
    )
    rows = self.call("preflight", code=1)["findings"]
    self.assertTrue(
      {"duplicate-cpp", "bridge-body"} <= {r["code"] for r in rows}
    )

  def test_filter_and_retry_cannot_prove_success(self):
    log = self.file(
      "out/run.log",
      "test dns::ok ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out;\n",
    )
    summary = self.root / "out/summary.json"
    save(
      summary,
      {
        "per_iteration_data": [
          {"Test.Flaky": [{"status": "FAILED"}, {"status": "SUCCESS"}]}
        ]
      },
    )
    for mode in ("rust", "gtest"):
      with self.assertRaises(ValueError):
        runner.results(mode, log, summary, {}, self.root)
    log.write_text(log.read_text().replace("1 filtered", "0 filtered"))
    self.assertEqual(
      runner.results("rust", log, summary, {}, self.root)["passed"], ["dns::ok"]
    )

  def test_measured_metrics(self):
    self.call("inspect", "dns")
    self.call("inspect", "dns")
    self.call(
      "usage",
      "--agent",
      "dns",
      "--cached-tokens",
      "8",
      "--input-tokens",
      "10",
      "--output-tokens",
      "2",
      "--quota-left",
      "70",
    )
    self.call("usage", "--quota-left", "120", code=2)
    info = self.call("metrics")
    self.assertEqual(info["reported_usage"]["input_tokens"], 10)
    self.assertEqual(info["last_reported_quota"]["remaining_percent"], 70)
    self.assertEqual(info["repeated_requests_same_head"], 1)
    self.assertGreater(info["same_file_content_read_again"], 0)
    self.assertEqual(info["instrumented_counts"]["briefings"], 2)


if __name__ == "__main__":
  unittest.main()
