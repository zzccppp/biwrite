import assert from "node:assert/strict";
import { test } from "node:test";
import { LastRequest } from "./lastRequest.ts";

/** Jobs that end when told to, and what they did. */
function jobs() {
  const log: string[] = [];
  const end: Record<string, () => void> = {};
  const job = (name: string) => async (current: () => boolean) => {
    log.push(`${name} starts`);
    await new Promise<void>((resolve) => (end[name] = resolve));
    log.push(`${name} ${current() ? "ends" : "no longer counts"}`);
  };
  return { log, end, job };
}
const settled = () => new Promise((resolve) => setTimeout(resolve, 0));

test("requests: one made while another runs follows it, the last of several", async () => {
  const { log, end, job } = jobs();
  const queue = new LastRequest();
  const first = queue.run(job("a"));
  void queue.run(job("b"));
  void queue.run(job("c"));
  assert.deepEqual(log, ["a starts"]);
  end.a();
  await settled();
  assert.deepEqual(log, ["a starts", "a ends", "c starts"]);
  end.c();
  await first;
  void queue.run(job("d"));
  assert.equal(log.at(-1), "d starts");
});

test("requests: one that waits ends with its own job, not at once", async () => {
  const { log, end, job } = jobs();
  const queue = new LastRequest();
  void queue.run(job("a"));
  let over = false;
  void queue.run(job("b")).then(() => (over = true));
  const all = queue.ended;
  await settled();
  assert.equal(over, false);
  end.a();
  await settled();
  assert.deepEqual([log.at(-1), over], ["b starts", false]);
  end.b();
  await all;
  assert.equal(over, true);
});

test("requests: after a stop the next one starts at once, and the stopped one counts no more", async () => {
  const { log, end, job } = jobs();
  const queue = new LastRequest();
  const first = queue.run(job("a"));
  void queue.run(job("b"));
  queue.stop();
  const next = queue.run(job("c"));
  assert.deepEqual(log, ["a starts", "c starts"]);
  void queue.run(job("d"));
  end.a();
  await first;
  // The stopped one's end starts nothing of the one after it.
  assert.deepEqual(log, ["a starts", "c starts", "a no longer counts"]);
  end.c();
  await settled();
  assert.equal(log.at(-1), "d starts");
  end.d();
  await next;
  assert.equal(log.at(-1), "d ends");
});
