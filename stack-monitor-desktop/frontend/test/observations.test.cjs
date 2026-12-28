const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');
const vm = require('node:vm');

const sourcePath = path.join(__dirname, '../src/main.js');
const source = fs.readFileSync(sourcePath, 'utf8').replace(/^import .*;\n/gm, '');
const event = event_id => ({
  event_id, observed_at: '2026-12-01T00:00:00Z',
  kind: 'fixture', status: 'completed', payload: { summary: event_id },
});

async function renderer() {
  const elements = new Map();
  const timelineRequests = [];
  let listener;
  const element = selector => {
    if (!elements.has(selector)) {
      elements.set(selector, {
        innerHTML: '',
        value: '',
        addEventListener() {},
        querySelectorAll() { return []; },
        insertAdjacentHTML() {},
      });
    }
    return elements.get(selector);
  };
  const ctx = vm.createContext({
    document: { querySelector: element, querySelectorAll: () => [] },
    window: { addEventListener() {} },
    invoke(command) {
      if (command === 'health' || command === 'coverage') return Promise.resolve({});
      assert.equal(command, 'timeline');
      return new Promise((resolve, reject) => timelineRequests.push({
        reply(ids) { resolve({ events: ids.map(event), history_complete: false }); },
        fail() { reject(new Error('collector unavailable')); },
      }));
    },
    async listen(name, callback) {
      assert.equal(name, 'observation-live');
      listener = callback;
      return () => {};
    },
  });
  vm.runInContext(source, ctx, { filename: sourcePath });
  timelineRequests.shift().reply(['initial']);
  await new Promise(setImmediate);
  const ids = () => JSON.parse(vm.runInContext('JSON.stringify(observations.map(event => event.event_id))', ctx));
  assert.deepEqual(ids(), ['initial']);

  return {
    ids,
    timeline: element('#timeline'),
    refresh() {
      const done = vm.runInContext('refreshView()', ctx);
      return { done, ...timelineRequests.shift() };
    },
    live(id, cursor = 1) {
      listener({ payload: { cursor, observation: event(id) } });
    },
  };
}

test('an older refresh cannot replace a newer response', async () => {
  const ui = await renderer();
  const old = ui.refresh();
  const current = ui.refresh();
  current.reply(['newer']);
  await current.done;
  old.reply(['older']);
  await old.done;
  assert.deepEqual(ui.ids(), ['newer']);
});

test('a refresh preserves events delivered during its snapshot', async () => {
  const ui = await renderer();
  const refresh = ui.refresh();
  ui.live('first', 1);
  ui.live('second', 2);
  refresh.reply(['first', 'initial']);
  await refresh.done;
  assert.deepEqual(ui.ids(), ['second', 'first', 'initial']);
});

test('a live event already displayed in history appears once', async () => {
  const ui = await renderer();
  ui.live('initial');
  assert.deepEqual(ui.ids(), ['initial']);
});

test('a stale error leaves the latest successful timeline visible', async () => {
  const ui = await renderer();
  const old = ui.refresh();
  const current = ui.refresh();
  current.reply(['newer']);
  await current.done;
  old.fail();
  await old.done;
  assert.match(ui.timeline.innerHTML, /newer/);
  assert.doesNotMatch(ui.timeline.innerHTML, /collector unavailable/);
});

test('the current failure is visible and a subsequent refresh can recover', async () => {
  const ui = await renderer();
  const refresh = ui.refresh();
  ui.live('local');
  refresh.fail();
  await refresh.done;
  assert.match(ui.timeline.innerHTML, /collector unavailable/);
  assert.deepEqual(ui.ids(), ['local', 'initial']);
  const retry = ui.refresh();
  retry.reply(['replacement']);
  await retry.done;
  assert.deepEqual(ui.ids(), ['replacement']);
});

test('live and snapshot reconciliation retains the 200-row limit', async () => {
  const ui = await renderer();
  const refresh = ui.refresh();
  const history = Array.from({ length: 200 }, (_, index) => `history-${index}`);
  ui.live('live');
  refresh.reply(history);
  await refresh.done;
  assert.equal(ui.ids().length, 200);
  assert.equal(ui.ids()[0], 'live');
  assert.equal(ui.ids().at(-1), 'history-198');
});
