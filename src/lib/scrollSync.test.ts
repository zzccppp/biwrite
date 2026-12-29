import assert from "node:assert/strict";
import test, { type TestContext } from "node:test";
import { ScrollSync, isScrollEcho, type ScrollSyncDeps } from "./scrollSync.ts";

function fixture(t: TestContext) {
  let frame: FrameRequestCallback | undefined;
  const globals = {
    requestAnimationFrame: (fn: FrameRequestCallback) => { frame = fn; return 1; },
    cancelAnimationFrame: () => { frame = undefined; },
    getComputedStyle: () => ({ paddingTop: "0px" }),
  };
  for (const [key, fn] of Object.entries(globals)) {
    const old = Object.getOwnPropertyDescriptor(globalThis, key);
    Object.defineProperty(globalThis, key, { configurable: true, value: fn });
    t.after(() => old ? Object.defineProperty(globalThis, key, old) : Reflect.deleteProperty(globalThis, key));
  }
  const scroller = () => ({ scrollTop: 0, scrollHeight: 5000, clientHeight: 200, getBoundingClientRect: () => ({ top: 10 }) });
  const left = scroller();
  const right = scroller();
  const range = (i: number) => ({ from: i * 100, to: i * 100 + 99 });
  const sync = new ScrollSync({
    editor: () => ({
      scrollDOM: left, get documentTop() { return 10 - left.scrollTop; },
      lineBlockAtHeight: (y: number) => ({ from: Math.floor(y) }),
      lineBlockAt: (pos: number) => ({ top: pos, bottom: pos + 1 }),
    }),
    right: () => right,
    active: () => 1,
    index: { size: 20, indexAtOrAfter: (pos: number) => Math.floor(pos / 100), rangeAt: range, range, idAt: (i: number) => i },
    block: (i: number) => ({ getBoundingClientRect: () => ({ top: 10 + i * 160 - right.scrollTop, height: 160 }) }),
  } as unknown as ScrollSyncDeps);
  return { sync, left, right, pending: () => !!frame, flush() { const fn = frame; frame = undefined; assert.ok(fn); fn(0); } };
}

test("scroll sync: coalesced writes do not swallow a new driver’s first wheel movement", (t) => {
  const { sync, left, right, flush } = fixture(t);
  for (const top of [40, 80]) {
    left.scrollTop = top;
    sync.onScroll("left");
    flush();
  }
  assert.equal(right.scrollTop, 128);
  sync.onScroll("right");
  sync.driver = "right";
  right.scrollTop += 24;
  sync.onScroll("right");
  flush();
  assert.equal(left.scrollTop, 95);
});

test("scroll sync: a real movement supersedes a still pending echo", (t) => {
  const { sync, left, right, flush } = fixture(t);
  left.scrollTop = 1250;
  sync.schedule();
  flush();
  assert.equal(right.scrollTop, 2000);
  sync.driver = "right";
  right.scrollTop += 80;
  sync.onScroll("right");
  flush();
  assert.equal(left.scrollTop, 1300);
});

test("scroll sync: echo requires the same element and actual subpixel position", () => {
  const element = { scrollTop: 50.5 } as HTMLElement;
  const pending = { element, top: 50.5 };
  assert.ok(isScrollEcho(pending, element));
  assert.ok(!isScrollEcho(pending, { scrollTop: 50.5 } as HTMLElement));
  element.scrollTop += 0.5;
  assert.ok(!isScrollEcho(pending, element));
});

test("scroll sync: file change cancels the old frame, echo and typing reveal", (t) => {
  const { sync, right, pending, flush } = fixture(t);
  sync.follow();
  flush();
  assert.equal(right.scrollTop, 136);
  sync.driver = "right";
  sync.schedule();
  sync.reset();
  assert.equal(sync.driver, "left");
  assert.equal(pending(), false);
  sync.driver = "right";
  sync.onScroll("right");
  assert.ok(pending());
  sync.driver = "left";
  flush();
  assert.equal(right.scrollTop, 0);
});
