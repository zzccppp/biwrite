import assert from "node:assert/strict";
import test from "node:test";
import { pagesOutsideRenderWindow } from "./pdfRenderWindow.ts";

test("PDF: cancel pending pages outside the prefetch window, including on fast reversal", () => {
  const jobs = new Map([1, 2, 3, 4].map((n) => [n, { done: false }]));
  assert.deepEqual(pagesOutsideRenderWindow(jobs, new Set([3, 4])), [1, 2]);
  assert.deepEqual(pagesOutsideRenderWindow(jobs, new Set([1, 2])), [3, 4]);
});

test("PDF: keep all visible pages and only two nearby completed canvases", () => {
  const pages = new Map(Array.from({ length: 100 }, (_, i) => [i + 1, { done: true }]));
  const visible = new Set([40, 41, 42, 43, 44]);
  for (const n of pagesOutsideRenderWindow(pages, visible)) pages.delete(n);
  assert.deepEqual([...pages.keys()], [39, 40, 41, 42, 43, 44, 45]);
  assert.equal(pagesOutsideRenderWindow(pages, new Set()).length, 7);
});
