import assert from "node:assert/strict";
import test from "node:test";
import { askFor, cut, fitScale, isPicture, MARGIN, opensWindow, pixelRatio } from "./exhibit.ts";
import type { OutlineEntry } from "./outline.ts";

test("pictures are told by their extension", () => {
  for (const name of ["a.pdf", "figs/B.PNG", "x.jpeg", "x.jpg", "y.svg", "z.webp"]) assert.ok(isPicture(name), name);
  for (const name of ["a.tex", "a.eps", "pdf", "a.pdf.bak", "refs.bib"]) assert.ok(!isPicture(name), name);
});

test("only figures and tables are shown, under their full caption", () => {
  const entry = { id: "1", file: "a.tex", line: 3, kind: "table", title: "Short", description: "The long caption", from: 5, to: 90, level: 1, children: [] } as OutlineEntry;
  assert.deepEqual(askFor(entry), { kind: "float", file: "a.tex", from: 5, to: 90, title: "The long caption" });
  assert.equal(askFor({ ...entry, kind: "heading" }), null);
});

test("a place is cut out with a margin and stays on its page", () => {
  assert.deepEqual(cut({ page: 1, left: 100, top: 50, width: 200, height: 80 }, 612, 792), { left: 100 - MARGIN, top: 50 - MARGIN, width: 200 + 2 * MARGIN, height: 80 + 2 * MARGIN });
  assert.deepEqual(cut({ page: 1, left: 2, top: 1, width: 700, height: 900 }, 612, 792), { left: 0, top: 0, width: 612, height: 792 });
  const off = cut({ page: 1, left: 900, top: 900, width: 5, height: 5 }, 612, 792);
  assert.ok(off.width >= 1 && off.height >= 1 && off.left < 612 && off.top < 792);
});

test("one picture fits both ways, several fit the width", () => {
  const tall = { width: 100, height: 400, most: 9 };
  assert.equal(fitScale([tall], { width: 300, height: 200 }), 0.5);
  assert.equal(fitScale([tall, { width: 150, height: 10, most: 9 }], { width: 300, height: 200 }), 2);
  assert.equal(fitScale([{ width: 10, height: 10, most: 2 }], { width: 300, height: 200 }), 2);
  assert.equal(fitScale([], { width: 300, height: 200 }), 0);
  assert.equal(fitScale([tall], { width: 0, height: 0 }), 0);
});

test("a large canvas gets fewer pixels", () => {
  assert.equal(pixelRatio(800, 600, 2), 2);
  const ratio = pixelRatio(8000, 8000, 2);
  assert.ok(ratio * ratio * 64_000_000 <= 16_000_001);
});

test("a window of its own is the default without storage", () => {
  assert.equal(opensWindow(), true);
});
