"""python3 -B test_stale_work.py HOOT_DIR STALE_LEDGER_BINARY   (needs rootless podman and the base image; no network, no model)"""
import json, pathlib, sys, tempfile, unittest
sys.dont_write_bytecode = True
sys.path.insert(0, str(pathlib.Path(__file__).parent))
from stale_work import Bench
ORIG = '''fn net(cents: Int) -> Int
  ex net(100) == 90
{ cents - cents / 10 }

fn label(cents: Int) -> Str
  ex label(100) == "net 90"
{ "net " ++ show(net(cents)) }

fn total(items: List[Int]) -> Int
  ex total([100, 200]) == 270
{ items.map(net).sum() }

fn fee(km: Int) -> Int
  ex fee(3) == 15
{ km * 5 }
'''
UNITS = (ORIG.replace("{ cents - cents / 10 }", "{ (cents - cents / 10) * 10 }").replace("net(100) == 90", "net(100) == 900")
         .replace("show(net(cents))", "show(net(cents) / 10)").replace("items.map(net).sum()", "items.map(|i| net(i) / 10).sum()"))
REFACTOR = ORIG.replace("{ cents - cents / 10 }", "{ (cents - cents / 10) + 0 }")
UNRELATED = ORIG + "\nfn other(n: Int) -> Int { n + 1 }\n"
STALE = "fn double_total(items: List[Int]) -> Int { items.map(net).sum() * 2 }"
FIXED = "fn double_total(items: List[Int]) -> Int { total(items) * 2 }"
FEE = "fn double_fee(items: List[Int]) -> Int { items.map(fee).sum() * 2 }"
HOOT, BINARY = sys.argv.pop(1), sys.argv.pop(1)

class Stale(unittest.TestCase):
    def setUp(self):
        self.t = tempfile.TemporaryDirectory(); self.b = Bench(HOOT, BINARY, self.t.name); self.b.publish(ORIG)
    def tearDown(self): self.b.close(); self.t.cleanup()
    def go(self, op="evaluate", name="double_total", src=STALE, **k):
        req, self.facts = self.b.consumer(name, src, **k); return self.b.ask(op=op, **req)
    def test_unit_change_is_withheld_then_fails_then_repair_passes(self):
        first = self.go(); self.assertEqual((first["fresh_outcome"], first["containers_run"]), ("passed", 1))
        control = self.go(name="double_fee", src=FEE); self.assertEqual(control["fresh_outcome"], "passed")
        self.b.publish(UNITS)
        held = self.go(); self.assertEqual(held["key"], first["key"])
        self.assertEqual((held["fresh_outcome"], held["requires_rerun"], held["containers_run"], held["reasons"]), (None, True, 0, ["BasisChanged"]))
        self.assertIn("closure.json", held["changed_inputs"][0])
        kept = self.go(name="double_fee", src=FEE)
        self.assertEqual((kept["fresh_outcome"], kept["containers_run"]), ("passed", 0))
        bad = self.go("rerun"); self.assertIn("failed", bad["fresh_outcome"]); self.assertEqual(bad["containers_run"], 1)
        again = self.go(); self.assertIn("failed", again["fresh_outcome"]); self.assertEqual(again["containers_run"], 0)
        fixed = self.go(src=FIXED); self.assertNotEqual(fixed["key"], first["key"]); self.assertEqual((fixed["fresh_outcome"], fixed["containers_run"]), ("passed", 1))
        self.assertGreaterEqual(len(self.b.ask(op="entries")["entries"]), 5)
    def test_equivalent_refactor_rechecks_and_passes(self):
        self.go(); self.b.publish(REFACTOR); self.assertTrue(self.go()["requires_rerun"]); r = self.go("rerun")
        self.assertEqual((r["fresh_outcome"], r["containers_run"]), ("passed", 1))
    def test_unrelated_edit_reuses_without_a_check(self):
        self.go(); pin = self.facts["pin"]; self.b.publish(UNRELATED); r = self.go()
        self.assertEqual((r["fresh_outcome"], r["containers_run"], self.facts["pin"]), ("passed", 0, pin))
    def test_restart_cannot_revive_a_verdict(self):
        self.go(); self.assertGreater(self.b.ask(op="restart")["restarted_with_entries"], 0); r = self.go()
        self.assertEqual((r["prior_outcome"], r["fresh_outcome"], r["reasons"], r["containers_run"]), ("passed", None, ["DependencyIncomplete"], 0))
    def test_changed_kind_and_missing_input_are_refused(self):
        self.go(); req, _ = self.b.consumer("double_total", STALE); req["deps"][0]["kind"] = "read"
        self.assertEqual(self.b.ask(op="evaluate", **req)["reasons"], ["DependencyIncomplete"])
        req, _ = self.b.consumer("double_total", STALE); pathlib.Path(req["deps"][1]["path"]).unlink(); r = self.b.ask(op="evaluate", **req)
        self.assertEqual((r["fresh_outcome"], r["requires_rerun"]), (None, True)); self.assertIn("missing", r["changed_inputs"][0])
        self.assertIn("does not exist", self.b.ask(op="rerun", **req)["error"])
    def test_project_change_is_a_new_key(self):
        a = self.go(); req, _ = self.b.consumer("double_total", STALE); (pathlib.Path(req["project"]) / "note.txt").write_text("x"); r = self.b.ask(op="evaluate", **req)
        self.assertNotEqual(r["key"], a["key"]); self.assertEqual(r["containers_run"], 1)
    def test_change_during_the_check_is_not_published(self):
        req, _ = self.b.consumer("double_total", STALE); f = req["deps"][0]["path"]
        self.b.hook.write_text(f"echo changed >> {f}\n"); r = self.b.ask(op="evaluate", **req)
        self.assertEqual((r["fresh_outcome"], r["requires_rerun"], r["containers_run"]), (None, True, 1))
    def test_aba_during_the_check_is_a_known_gap(self):
        # A -> B -> A inside one check is invisible to before/after hashing. Recorded, not solved.
        req, _ = self.b.consumer("double_total", STALE); f = req["deps"][0]["path"]
        self.b.hook.write_text(f"cp {f} {f}.a; echo B > {f}; cp {f}.a {f}; rm {f}.a\n"); r = self.b.ask(op="evaluate", **req)
        self.assertEqual(r["fresh_outcome"], "passed")
    def test_check_is_contained(self):
        req, _ = self.b.consumer("double_total", STALE); p = pathlib.Path(req["project"])
        (p / "check.sh").write_text('test ! -e /home/sikmindz && ! (exec 3<>/dev/tcp/1.1.1.1/53) 2>/dev/null\n')
        self.assertEqual(self.b.ask(op="evaluate", **req)["fresh_outcome"], "passed")

if __name__ == "__main__": unittest.main(verbosity=2)
