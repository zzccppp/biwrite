import assert from "node:assert/strict";
import test from "node:test";
import {
  IDENTITY_PREVIEW,
  MAX_PDF_ZOOM,
  MIN_PDF_ZOOM,
  captureZoomAnchor,
  clampPdfZoom,
  computeAnchoredScroll,
  fitPdfZoom,
  nextGestureZoom,
  nextWheelZoom,
  parsePdfZoom,
  roundPdfZoom,
  settlePdfZoom,
  stepPreviewTransform,
  untransformedClientPoint,
  wheelZoomFactor,
} from "./pdfZoom.ts";

test("pdfZoom: clamping, rounding, parsing, and fit width", () => {
  assert.equal(clampPdfZoom(1.25), 1.25);
  assert.equal(clampPdfZoom(0.05), MIN_PDF_ZOOM);
  assert.equal(clampPdfZoom(99), MAX_PDF_ZOOM);
  assert.equal(clampPdfZoom(NaN), 1);
  assert.equal(clampPdfZoom(Infinity), 1);

  assert.equal(roundPdfZoom(1.156), 1.16);
  assert.equal(roundPdfZoom(0.1), MIN_PDF_ZOOM);
  assert.equal(settlePdfZoom(1.2346), 1.235);
  assert.equal(settlePdfZoom(5), MAX_PDF_ZOOM);

  assert.equal(parsePdfZoom(null), "fit");
  assert.equal(parsePdfZoom("fit"), "fit");
  assert.equal(parsePdfZoom("1.5"), 1.5);
  assert.equal(parsePdfZoom("1.235"), 1.235);
  assert.equal(parsePdfZoom("0.1"), "fit");
  assert.equal(parsePdfZoom("5"), "fit");
  assert.equal(parsePdfZoom("garbage"), "fit");

  assert.equal(fitPdfZoom(648, 612), 1);
  assert.equal(fitPdfZoom(0, 612), MIN_PDF_ZOOM);
  assert.equal(fitPdfZoom(5000, 612), MAX_PDF_ZOOM);
  assert.equal(fitPdfZoom(648, 0), 1);
});

test("pdfZoom: wheel pinch scaling is smooth, symmetric, and bounded across deltaModes", () => {
  assert.equal(wheelZoomFactor(0), 1);
  assert.equal(wheelZoomFactor(NaN), 1);

  // Small trackpad pinch deltas change smoothly and invert symmetrically.
  const up = wheelZoomFactor(-3, 0);
  const down = wheelZoomFactor(3, 0);
  assert.ok(up > 1 && up < 1.05);
  assert.ok(down < 1 && down > 0.95);
  assert.ok(Math.abs(up * down - 1) < 1e-12);

  // Small increments do not stall (no premature 2-decimal rounding).
  let z = 1;
  for (let i = 0; i < 40; i++) z = nextWheelZoom(z, -2, 0);
  assert.ok(z > 1.8 && z < 2.0, `expected smooth cumulative zoom around 1.9, got ${z}`);
  for (let i = 0; i < 40; i++) z = nextWheelZoom(z, 2, 0);
  assert.ok(Math.abs(z - 1) < 1e-9, `expected symmetric return to 1, got ${z}`);

  // Large discrete mouse-wheel clicks (pixel, line, page modes) are capped cleanly.
  const pxClick = wheelZoomFactor(-120, 0);
  const lineClick = wheelZoomFactor(-3, 1);
  const pageClick = wheelZoomFactor(-1, 2);
  assert.equal(pxClick, lineClick);
  assert.equal(pxClick, pageClick);
  assert.ok(pxClick > 1.15 && pxClick < 1.25);

  // Respects min and max bounds.
  assert.equal(nextWheelZoom(MAX_PDF_ZOOM, -50, 0), MAX_PDF_ZOOM);
  assert.equal(nextWheelZoom(MIN_PDF_ZOOM, 50, 0), MIN_PDF_ZOOM);
});

test("pdfZoom: macOS GestureEvent cumulative scale", () => {
  assert.equal(nextGestureZoom(1.0, 1.0), 1.0);
  assert.equal(nextGestureZoom(1.0, 1.5), 1.5);
  assert.equal(nextGestureZoom(2.0, 0.5), 1.0);
  assert.equal(nextGestureZoom(2.0, 3.0), MAX_PDF_ZOOM);
  assert.equal(nextGestureZoom(0.5, 0.2), MIN_PDF_ZOOM);
  assert.equal(nextGestureZoom(1.25, 0), 1.25);
  assert.equal(nextGestureZoom(1.25, -1), 1.25);
  assert.equal(nextGestureZoom(1.25, NaN), 1.25);
});

test("pdfZoom: anchored scroll pins the exact point under the cursor across pages and fixed gaps", () => {
  // 10 pages, each 500x800 at zoom=1, 16px top padding, 14px gap.
  // Page 10 starts at y = 16 + 9 * (800 + 14) = 7342.
  const scrollerBefore = { left: 20, top: 40, width: 700, height: 600 };
  const scrollTopBefore = 7500;
  const page10TopBefore = scrollerBefore.top + 7342 - scrollTopBefore; // -118
  const pages = [
    { page: 9, rect: { left: 120, top: page10TopBefore - 814, width: 500, height: 800 } },
    { page: 10, rect: { left: 120, top: page10TopBefore, width: 500, height: 800 } },
  ];

  // Cursor at midpoint of page 10: clientX = 370 (rx=0.5), clientY = 282 (ry=0.5).
  const anchor = captureZoomAnchor(scrollerBefore, pages, 370, 282);
  assert.ok(anchor);
  assert.equal(anchor.page, 10);
  assert.equal(anchor.rx, 0.5);
  assert.equal(anchor.ry, 0.5);
  assert.equal(anchor.offsetX, 0);
  assert.equal(anchor.offsetY, 0);

  // Zoom to 2x: page 10 is now 1000x1600, at x=18 (left padding) and y = 16 + 9 * (1600 + 14) = 14542.
  const scrollerAfter = {
    ...scrollerBefore,
    scrollLeft: 0,
    scrollTop: scrollTopBefore,
    scrollWidth: 1036,
    scrollHeight: 16500,
  };
  const page10After = {
    left: scrollerAfter.left + 18 - scrollerAfter.scrollLeft,
    top: scrollerAfter.top + 14542 - scrollerAfter.scrollTop,
    width: 1000,
    height: 1600,
  };

  const next = computeAnchoredScroll(anchor, scrollerAfter, page10After);
  // Check that page 10 midpoint lands back at clientX=370, clientY=282.
  const screenX = scrollerAfter.left + (18 + 500) - next.scrollLeft;
  const screenY = scrollerAfter.top + (14542 + 800) - next.scrollTop;
  assert.equal(screenX, 370);
  assert.equal(screenY, 282);
});

test("pdfZoom: anchored scroll handles pointer in inter-page gap and side margins gracefully", () => {
  const scroller = { left: 0, top: 0, width: 600, height: 600 };
  const pages = [
    { page: 1, rect: { left: 100, top: 16, width: 400, height: 500 } },
    { page: 2, rect: { left: 100, top: 530, width: 400, height: 500 } },
  ];

  // Pointer in the 14px gap (5px below page 1) and 50px left of page 1.
  const anchor = captureZoomAnchor(scroller, pages, 50, 521);
  assert.ok(anchor);
  assert.equal(anchor.page, 1);
  assert.equal(anchor.rx, 0);
  assert.equal(anchor.offsetX, -50);
  assert.equal(anchor.ry, 1);
  assert.equal(anchor.offsetY, 5);

  // Zoom 2x: page 1 becomes 800x1000 at (18, 16).
  const next = computeAnchoredScroll(
    anchor,
    { ...scroller, scrollLeft: 0, scrollTop: 0, scrollWidth: 836, scrollHeight: 2200 },
    { left: 18, top: 16, width: 800, height: 1000 },
  );
  // Horizontal clamps cleanly to 0; vertical keeps 5px below page 1 at vy=521.
  assert.equal(next.scrollLeft, 0);
  assert.equal(next.scrollTop, 16 + 1000 + 5 - 521);
});

test("pdfZoom: GPU preview transform keeps cursor stationary and maps seamlessly on commit", () => {
  const scroller = { left: 20, top: 40, scrollLeft: 100, scrollTop: 300 };

  // Stationary cursor at viewport offset (250, 200) scales 1 -> 1.5 -> 2.0.
  const p1 = stepPreviewTransform(IDENTITY_PREVIEW, 1.5, scroller.scrollLeft, scroller.scrollTop, 250, 200);
  const p2 = stepPreviewTransform(p1, 2.0, scroller.scrollLeft, scroller.scrollTop, 250, 200);
  const orig = untransformedClientPoint(p2, scroller, 250, 200);
  assert.ok(Math.abs(orig.clientX - (scroller.left + 250)) < 1e-9);
  assert.ok(Math.abs(orig.clientY - (scroller.top + 200)) < 1e-9);

  // Moving the cursor mid-gesture from (250, 200) to (180, 140) pivots smoothly around the new point.
  const beforeMove = untransformedClientPoint(p1, scroller, 180, 140);
  const pMoved = stepPreviewTransform(p1, 2.0, scroller.scrollLeft, scroller.scrollTop, 180, 140);
  const afterMove = untransformedClientPoint(pMoved, scroller, 180, 140);
  assert.ok(Math.abs(afterMove.clientX - beforeMove.clientX) < 1e-9);
  assert.ok(Math.abs(afterMove.clientY - beforeMove.clientY) < 1e-9);
});
