"""Stale-work bridge: Hoot dependency closure -> declared inputs -> the real RevalidatingLedger, contained.

Library use: `Bench` below. A consumer's declared inputs are its checker-discovered closure (native pin, full
source digest, checker version), the oracle and the base image id. Unrelated library edits stay outside it."""
import hashlib, json, os, pathlib, shutil, subprocess, sys, tempfile
sys.dont_write_bytecode = True
HERE = pathlib.Path(__file__).resolve().parent
CASES = [[100, 200], [], [0], [105, 199], [7], [9, 9, 9], [99, 100, 101], [1, 10, 11, 12345]]

class Bench:
    def __init__(self, hoot, binary, work, base="localhost/rpcr-check:1"):
        self.hoot, self.work, self.base = pathlib.Path(hoot), pathlib.Path(work), base
        self.image = "localhost/rpcr-stale-" + hashlib.sha256(str(self.work).encode()).hexdigest()[:10]
        sys.path.insert(0, str(self.hoot / "proto"))
        self.log = self.work / "podman-runs.log"; self.log.touch()
        self.hook = self.work / "during-check.sh"
        shim = self.work / "bin"; shim.mkdir()
        # Counts container check runs independently of the ledger, and can inject a change mid-check.
        (shim / "podman").write_text(f'#!/bin/bash\nif [ "$1" = run ]; then echo run >> "{self.log}"; [ -f "{self.hook}" ] && bash "{self.hook}"; fi\nexec /usr/bin/podman "$@"\n')
        (shim / "podman").chmod(0o755)
        self.base_id = subprocess.run(["podman", "image", "inspect", base, "--format", "{{.Id}}"], capture_output=True, text=True, check=True).stdout.strip()
        self.proc = subprocess.Popen([binary, self.image], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                                     env=dict(os.environ, PATH=f"{shim}:{os.environ['PATH']}"))
    def ask(self, **req):
        before = self.runs(); self.proc.stdin.write(json.dumps(req) + "\n"); self.proc.stdin.flush()
        out = json.loads(self.proc.stdout.readline()); out["containers_run"] = self.runs() - before; return out
    def runs(self): return len(self.log.read_text().splitlines())
    def store(self, text):
        from al.store import Store
        d = tempfile.mkdtemp(dir=self.work); s = Store(d + "/s", executor="reference", max_steps=50000); s.init()
        r = s.import_text(text)
        if not r.get("ok") or r.get("errors"): raise ValueError("Hoot source refused: " + repr(r)[:300])
        return s
    def publish(self, library):
        """Install a library version: this is the change a consumer never sees in its own project."""
        self.library = library; ctx = self.work / "ctx"; shutil.rmtree(ctx, ignore_errors=True); ctx.mkdir()
        shutil.copytree(self.hoot / "proto/al", ctx / "lang/al", ignore=shutil.ignore_patterns("__pycache__"))
        shutil.copy(HERE / "check.py", ctx); (ctx / "library.hoot").write_text(library); (ctx / "cases.json").write_text(json.dumps(CASES))
        (ctx / "Containerfile").write_text(f"FROM {self.base}\nCOPY . /opt/\n")
        subprocess.run(["podman", "build", "-q", "-t", self.image, str(ctx)], check=True, capture_output=True)
    def consumer(self, name, source, project="p"):
        """Project directory, the patch that writes the consumer, and the declared inputs observed now."""
        from al.procs import pin
        from al.store import CHECKER_VERSION
        p = self.work / f"{name}-{project}"; p.mkdir(exist_ok=True)
        (p / "check.sh").write_text("exec python3 -I -B /opt/check.py\n"); (p / "target.txt").write_text(name + "\n"); (p / "consumer.hoot").write_text("-- placeholder\n")
        patch = json.dumps({"patch_id": "6f1c2a52-8a7e-4e0a-9d43-0a6c1e2f9b11", "summary": name, "notes": [], "edits": [{"path": "consumer.hoot", "mode": "Modify",
                "ops": [{"Replace": {"range": {"start": 1, "end_exclusive": 2}, "lines": source.strip().splitlines()}}]}]})
        s = self.store(self.library + "\n" + source); c = s.checker(); seen, todo = {name}, [name]
        while todo:
            f = todo.pop()
            for a, to, *_ in c.refs:
                to = to if to in s.defs else to.split(".")[0]
                if a == f and to in s.defs and to not in seen: seen.add(to); todo.append(to)
        d = self.work / f"declared-{name}"; d.mkdir(exist_ok=True)
        facts = {"pin": pin(s, name), "checker": CHECKER_VERSION, "closure": sorted(seen),
                 "closure_sha256": hashlib.sha256("\0".join(s.defs[n] for n in sorted(seen)).encode()).hexdigest()}
        (d / "closure.json").write_text(json.dumps(facts, sort_keys=True))
        (d / "oracle.sha256").write_text(hashlib.sha256((HERE / "check.py").read_bytes() + json.dumps(CASES).encode()).hexdigest())
        (d / "image.txt").write_text(self.base_id)
        return dict(project=str(p), patch=patch, deps=[dict(path=str(d / "closure.json"), kind="closure"),
                    dict(path=str(d / "oracle.sha256"), kind="requirement"), dict(path=str(d / "image.txt"), kind="read")]), facts
    def close(self):
        self.proc.stdin.close(); self.proc.wait(); subprocess.run(["podman", "rmi", "-f", self.image], capture_output=True)
