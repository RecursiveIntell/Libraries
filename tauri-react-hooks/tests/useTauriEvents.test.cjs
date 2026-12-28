const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");
const ts = require("typescript");

const source = fs.readFileSync(path.join(__dirname, "../src/useTauriEvents.ts"), "utf8");
const { outputText } = ts.transpileModule(source, {
  compilerOptions: { module: ts.ModuleKind.CommonJS },
});

function mount(bindings) {
  const requests = new Map();
  const errors = [];
  const exports = {};
  let dispose;
  vm.runInNewContext(outputText, {
    exports,
    console: { error: (...args) => errors.push(args.map(String).join(" ")) },
    require(name) {
      if (name === "react") {
        return {
          useRef: (current) => ({ current }),
          useEffect: (effect) => { dispose = effect(); },
        };
      }
      assert.equal(name, "@tauri-apps/api/event");
      return {
        listen: (event, callback) => new Promise((resolve, reject) => {
          requests.set(event, { resolve, reject, emit: (payload) => callback({ payload }) });
        }),
      };
    },
  });
  exports.useTauriEvents(bindings);
  return { requests, errors, dispose };
}

const flush = () => new Promise((resolve) => setImmediate(resolve));

test("partial registration removes the active listener and silences its callback", async () => {
  const output = [];
  let removed = 0;
  const hook = mount({ status: (value) => output.push(value), summary() {} });
  const status = hook.requests.get("status");
  status.resolve(() => { removed += 1; });
  await flush();
  status.emit("before failure");
  hook.requests.get("summary").reject(new Error("registration rejected"));
  await flush();
  status.emit("after failure");
  hook.dispose();
  assert.deepEqual(output, ["before failure"]);
  assert.equal(removed, 1);
  assert.match(hook.errors[0], /subscribe.*registration rejected/);
});

test("a listener that registers after another one fails is immediately removed", async () => {
  let removed = 0;
  const hook = mount({ status() {}, summary() {} });
  hook.requests.get("status").reject(new Error("registration rejected"));
  await flush();
  hook.requests.get("summary").resolve(() => { removed += 1; });
  await flush();
  hook.dispose();
  assert.equal(removed, 1);
  assert.equal(hook.errors.length, 1);
});

test("disposal removes both the early and late listeners exactly once", async () => {
  const removed = [];
  const hook = mount({ status() {}, summary() {} });
  hook.requests.get("status").resolve(() => removed.push("status"));
  await flush();
  hook.dispose();
  assert.deepEqual(removed, ["status"]);
  hook.requests.get("summary").resolve(() => removed.push("summary"));
  await flush();
  assert.deepEqual(removed, ["status", "summary"]);
  assert.deepEqual(hook.errors, []);
});

test("a rejected unsubscribe does not prevent cleanup of the rest", async () => {
  let removed = 0;
  const hook = mount({ status() {}, summary() {} });
  hook.requests.get("status").resolve(async () => { throw new Error("unsubscribe rejected"); });
  hook.requests.get("summary").resolve(() => { removed += 1; });
  await flush();
  hook.dispose();
  await flush();
  assert.equal(removed, 1);
  assert.match(hook.errors[0], /unsubscribe.*unsubscribe rejected/);
});
