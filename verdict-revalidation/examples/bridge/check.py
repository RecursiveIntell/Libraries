"""Runs inside the container. The library and this oracle are read-only image content;
only /workspace/consumer.hoot comes from the candidate. Expected values never call Hoot code."""
import json, pathlib, sys, tempfile
sys.dont_write_bytecode = True
sys.path.insert(0, "/opt/lang")
from al.store import Store
want = {"double_total": lambda v: 2 * sum(c - c // 10 for c in v), "double_fee": lambda v: 2 * sum(5 * k for k in v)}
name = pathlib.Path("/workspace/target.txt").read_text().strip()
with tempfile.TemporaryDirectory() as t:
    s = Store(t + "/s", executor="reference", max_steps=50000); s.init()
    r = s.import_text(pathlib.Path("/opt/library.hoot").read_text() + "\n" + pathlib.Path("/workspace/consumer.hoot").read_text())
    if not r.get("ok") or r.get("errors"):
        print("consumer.hoot:1: load failed"); sys.exit(1)
    bad = n = 0
    for v in json.loads(pathlib.Path("/opt/cases.json").read_text()):
        got = s.run(f"{name}([{', '.join(map(str, v))}])", grants=()); n += 1
        if got.get("value") != str(want[name](v)):
            bad += 1; print(f"consumer.hoot:1: contract {name}({v}) expected {want[name](v)} got {got.get('value')}")
    print(f"checked {n} cases, {bad} wrong"); sys.exit(1 if bad or not n else 0)
