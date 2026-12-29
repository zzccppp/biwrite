import assert from "node:assert/strict";
import { test } from "node:test";
import { roomiest } from "./toolbarFit.ts";

test("toolbar: labels go only as far as the file name needs", () => {
  // Widths of the controls at each level, and room kept for the name.
  const controls = [1600, 1480, 1277, 1150, 940, 800, 735];
  const at = (width: number) => roomiest((level) => width - controls[level] >= 54);
  assert.equal(at(2560), 0);
  assert.equal(at(1654), 0);
  assert.equal(at(1653), 1);
  assert.equal(at(1280), 3);
  assert.equal(at(1200), 4);
  assert.equal(at(700), 6);
});
