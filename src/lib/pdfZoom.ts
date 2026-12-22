// Pure helpers for PDF viewer zoom: clamping, storage, wheel/trackpad pinch
// scaling, and cursor-anchored scroll compensation.

export const PDF_ZOOM_KEY = "biwrite.pdf.zoom";
export const MIN_PDF_ZOOM = 0.3;
export const MAX_PDF_ZOOM = 4;
/** Horizontal padding around pages inside `.scroller` (`.pages` left + right padding). */
export const PDF_FIT_PADDING = 36;
/** Step multiplier for the toolbar `+` / `−` buttons. */
export const PDF_ZOOM_STEP = 1.15;
/** Delay after the last wheel-zoom event before committing layout and crisp re-rendering. */
export const ZOOM_RENDER_DEBOUNCE_MS = 140;

/** Exponential sensitivity per normalized pixel of `wheel` deltaY. */
const WHEEL_ZOOM_SENSITIVITY = 0.008;
/** Pixel equivalent of one line (`DOM_DELTA_LINE`) for mouse wheels. */
const WHEEL_LINE_PX = 16;
/** Pixel equivalent of one page (`DOM_DELTA_PAGE`) for mouse wheels. */
const WHEEL_PAGE_PX = 100;
/** Cap a single wheel event so discrete mouse-wheel clicks stay smooth (~21% max/click). */
const MAX_WHEEL_DELTA_PX = 24;

export type PdfZoomMode = "fit" | number;

/** WebKit (macOS WKWebView / Safari) trackpad pinch gesture event. */
export interface WebKitGestureEvent extends UIEvent {
  readonly scale: number;
  readonly rotation: number;
  readonly clientX: number;
  readonly clientY: number;
}

export interface RectLike {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface ScrollBox extends RectLike {
  scrollLeft: number;
  scrollTop: number;
  scrollWidth: number;
  scrollHeight: number;
}

export interface PageRect {
  page: number;
  rect: RectLike;
}

/**
 * Compositor-only GPU preview transform applied to `.pages` (`transform-origin: 0 0`)
 * during an active pinch gesture, avoiding layout and `.textLayer` reflow on every frame.
 */
export interface PreviewTransform {
  scale: number;
  tx: number;
  ty: number;
}

export const IDENTITY_PREVIEW: PreviewTransform = { scale: 1, tx: 0, ty: 0 };

/**
 * Advance a GPU preview transform to `nextScale` while keeping the content currently
 * visually at viewport offset `(vx, vy)` fixed under the pointer.
 */
export function stepPreviewTransform(
  current: PreviewTransform,
  nextScale: number,
  scrollLeft: number,
  scrollTop: number,
  vx: number,
  vy: number,
): PreviewTransform {
  if (!Number.isFinite(nextScale) || nextScale <= 0) return current;
  const sx = scrollLeft + vx;
  const sy = scrollTop + vy;
  const ux = (sx - current.tx) / current.scale;
  const uy = (sy - current.ty) / current.scale;
  return {
    scale: nextScale,
    tx: sx - ux * nextScale,
    ty: sy - uy * nextScale,
  };
}

/**
 * Map a viewport offset `(vx, vy)` under `preview` back to its untransformed
 * client coordinate relative to `scroller` before removing the CSS transform.
 */
export function untransformedClientPoint(
  preview: PreviewTransform,
  scroller: Pick<ScrollBox, "left" | "top" | "scrollLeft" | "scrollTop">,
  vx: number,
  vy: number,
): { clientX: number; clientY: number } {
  const ux = (scroller.scrollLeft + vx - preview.tx) / preview.scale;
  const uy = (scroller.scrollTop + vy - preview.ty) / preview.scale;
  return {
    clientX: scroller.left + ux - scroller.scrollLeft,
    clientY: scroller.top + uy - scroller.scrollTop,
  };
}

/**
 * A point on (or near) a PDF page anchored to a viewport position while zooming,
 * so the content under the cursor stays stationary as page dimensions change.
 */
export interface ZoomAnchor {
  /** 1-based page number. */
  page: number;
  /** Horizontal position within the page, clamped to [0, 1]. */
  rx: number;
  /** Vertical position within the page, clamped to [0, 1]. */
  ry: number;
  /** Fixed pixel offset when the cursor lies outside the page box (margins / gaps). */
  offsetX: number;
  offsetY: number;
  /** Cursor offset relative to the scroller viewport's top-left corner. */
  vx: number;
  vy: number;
}

export function clampPdfZoom(zoom: number): number {
  if (!Number.isFinite(zoom)) return 1;
  return Math.min(MAX_PDF_ZOOM, Math.max(MIN_PDF_ZOOM, zoom));
}

/** Round to 2 decimal places (used for discrete toolbar steps and storage). */
export function roundPdfZoom(zoom: number): number {
  return Math.round(clampPdfZoom(zoom) * 100) / 100;
}

/** Round to 3 decimal places when committing continuous gestures (avoids visible snap). */
export function settlePdfZoom(zoom: number): number {
  return Math.round(clampPdfZoom(zoom) * 1000) / 1000;
}

export function parsePdfZoom(raw: string | null): PdfZoomMode {
  if (raw === null) return "fit";
  const n = parseFloat(raw);
  return Number.isFinite(n) && n >= MIN_PDF_ZOOM && n <= MAX_PDF_ZOOM ? n : "fit";
}

export function fitPdfZoom(paneWidth: number, maxPageWidth: number, padding = PDF_FIT_PADDING): number {
  if (!Number.isFinite(maxPageWidth) || maxPageWidth <= 0) return 1;
  if (!Number.isFinite(paneWidth)) return MIN_PDF_ZOOM;
  return clampPdfZoom((paneWidth - padding) / maxPageWidth);
}

/**
 * Multiplicative zoom factor for a single `wheel` event with `ctrlKey: true`
 * (Windows/Chromium/Firefox trackpad pinch and physical `Ctrl + scroll`).
 * Negative `deltaY` zooms in (`> 1`), positive `deltaY` zooms out (`< 1`).
 */
export function wheelZoomFactor(deltaY: number, deltaMode = 0): number {
  if (!Number.isFinite(deltaY) || deltaY === 0) return 1;
  let px = deltaY;
  if (deltaMode === 1) px *= WHEEL_LINE_PX;
  else if (deltaMode === 2) px *= WHEEL_PAGE_PX;
  const clamped = Math.max(-MAX_WHEEL_DELTA_PX, Math.min(MAX_WHEEL_DELTA_PX, px));
  return Math.exp(-clamped * WHEEL_ZOOM_SENSITIVITY);
}

/** Next zoom level from a `wheel` (`ctrlKey: true`) event. */
export function nextWheelZoom(currentZoom: number, deltaY: number, deltaMode = 0): number {
  return clampPdfZoom(clampPdfZoom(currentZoom) * wheelZoomFactor(deltaY, deltaMode));
}

/** Next zoom level from a WebKit `gesturechange` event (`scale` is cumulative from `gesturestart`). */
export function nextGestureZoom(baseZoom: number, scale: number): number {
  const base = clampPdfZoom(baseZoom);
  if (!Number.isFinite(scale) || scale <= 0) return base;
  return clampPdfZoom(base * scale);
}

/**
 * Capture the PDF point currently under `(clientX, clientY)` relative to `scroller`.
 * Picks the page containing `clientY`, or the vertically closest page when the
 * pointer lies in padding or an inter-page gap.
 */
export function captureZoomAnchor(
  scroller: RectLike,
  pages: ReadonlyArray<PageRect>,
  clientX: number,
  clientY: number,
): ZoomAnchor | null {
  if (pages.length === 0) return null;
  let best: PageRect | null = null;
  let bestDist = Infinity;
  for (const p of pages) {
    if (p.rect.width <= 0 || p.rect.height <= 0) continue;
    const top = p.rect.top;
    const bottom = top + p.rect.height;
    const dist = clientY < top ? top - clientY : clientY > bottom ? clientY - bottom : 0;
    if (dist < bestDist) {
      bestDist = dist;
      best = p;
      if (dist === 0) break;
    }
  }
  if (!best) return null;

  const { left, top, width, height } = best.rect;
  const right = left + width;
  const bottom = top + height;

  let rx: number;
  let offsetX = 0;
  if (clientX < left) {
    rx = 0;
    offsetX = clientX - left;
  } else if (clientX > right) {
    rx = 1;
    offsetX = clientX - right;
  } else {
    rx = (clientX - left) / width;
  }

  let ry: number;
  let offsetY = 0;
  if (clientY < top) {
    ry = 0;
    offsetY = clientY - top;
  } else if (clientY > bottom) {
    ry = 1;
    offsetY = clientY - bottom;
  } else {
    ry = (clientY - top) / height;
  }

  return {
    page: best.page,
    rx,
    ry,
    offsetX,
    offsetY,
    vx: clientX - scroller.left,
    vy: clientY - scroller.top,
  };
}

/**
 * Compute new `scrollLeft` and `scrollTop` after page layout updates to a new zoom,
 * keeping the anchored PDF point fixed at `(anchor.vx, anchor.vy)` in the viewport.
 */
export function computeAnchoredScroll(
  anchor: ZoomAnchor,
  scroller: ScrollBox,
  pageRect: RectLike,
): { scrollLeft: number; scrollTop: number } {
  const pageContentLeft = pageRect.left - scroller.left + scroller.scrollLeft;
  const pageContentTop = pageRect.top - scroller.top + scroller.scrollTop;

  const targetX = pageContentLeft + anchor.rx * pageRect.width + anchor.offsetX;
  const targetY = pageContentTop + anchor.ry * pageRect.height + anchor.offsetY;

  const maxLeft = Math.max(0, scroller.scrollWidth - scroller.width);
  const maxTop = Math.max(0, scroller.scrollHeight - scroller.height);

  return {
    scrollLeft: Math.min(maxLeft, Math.max(0, targetX - anchor.vx)),
    scrollTop: Math.min(maxTop, Math.max(0, targetY - anchor.vy)),
  };
}
