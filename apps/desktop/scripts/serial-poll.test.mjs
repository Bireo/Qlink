import test from "node:test";
import assert from "node:assert/strict";
import { serialPoll } from "../src/utils/serialPoll.ts";

const flush = () => new Promise(resolve => setImmediate(resolve));

test("a slow poll never overlaps; retiring it suppresses late results and future timers", async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let calls = 0, accepted = 0, resolve;
  const stop = serialPoll(() => {
    calls++;
    return new Promise(done => { resolve = done; });
  }, () => { accepted++; return "again"; }, 1500);
  t.mock.timers.tick(1499);
  assert.equal(calls, 0);
  t.mock.timers.tick(1);
  t.mock.timers.tick(6000);
  assert.equal(calls, 1);
  stop();
  resolve("late");
  await flush();
  t.mock.timers.tick(6000);
  assert.equal(accepted, 0);
  assert.equal(calls, 1);
});

test("a transient failure retries once per interval; a terminal result stops polling", async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  let calls = 0;
  const states = [];
  const stop = serialPoll(async () => {
    calls++;
    if (calls === 1) throw new Error("offline");
    return calls;
  }, value => {
    states.push(value);
    return value === 3 ? "stop" : "again";
  }, 1500);
  for (let i = 0; i < 7; ++i) {
    t.mock.timers.tick(1500);
    await flush();
  }
  assert.deepEqual(states, [2, 3]);
  assert.equal(calls, 3);
  stop();
});

test("replacing a poll before its first timer prevents that request", async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const calls = [];
  const old = serialPoll(async () => calls.push(1), () => "again", 15);
  old();
  const current = serialPoll(async () => calls.push(2), () => "stop", 15);
  t.mock.timers.tick(100);
  await flush();
  assert.deepEqual(calls, [2]);
  current();
});
