// A figure or table of the paper shown on its own, in a window beside the
// text or over the right pane: what can be shown, and where.

import type { OutlineEntry } from "./outline";

export interface PdfRegion {
  page: number;
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface ExhibitPart {
  name: string;
  mime: string;
  /** The places of a PDF to show. Empty: the whole file. */
  boxes: PdfRegion[];
}

export interface Exhibit {
  id: number;
  title: string;
  parts: ExhibitPart[];
}

export type ExhibitAsk =
  | { kind: "file"; file: string }
  /** `other`: of the paper in the language not edited, what `file` is in it. */
  | { kind: "float"; file: string; from: number; to: number; title: string; other?: string };

/** Files shown here. Others are shown in their folder. */
export function isPicture(path: string): boolean {
  return /\.(?:pdf|png|jpe?g|gif|webp|svg)$/i.test(path);
}

export function askFor(entry: OutlineEntry, other?: string): ExhibitAsk | null {
  if (entry.kind !== "figure" && entry.kind !== "table") return null;
  return { kind: "float", file: entry.file, from: entry.from, to: entry.to, title: entry.description || entry.title, ...(other === undefined ? {} : { other }) };
}

const WINDOW_KEY = "biwrite.exhibit.window";

/** Figures and tables open in a window of their own, unless the author turned that off. */
export function opensWindow(): boolean {
  try {
    return localStorage.getItem(WINDOW_KEY) !== "0";
  } catch {
    return true;
  }
}

export function setOpensWindow(on: boolean): void {
  try {
    localStorage.setItem(WINDOW_KEY, on ? "1" : "0");
  } catch {
    // The choice applies until the app is closed.
  }
}

/** Space around a place cut out of a page, in points. */
export const MARGIN = 9;

/** `box` with its margin, inside a page of `width` × `height` points. */
export function cut(box: PdfRegion, width: number, height: number): { left: number; top: number; width: number; height: number } {
  const left = Math.min(Math.max(0, box.left - MARGIN), Math.max(0, width - 1));
  const top = Math.min(Math.max(0, box.top - MARGIN), Math.max(0, height - 1));
  return {
    left,
    top,
    width: Math.max(1, Math.min(width, box.left + box.width + MARGIN) - left),
    height: Math.max(1, Math.min(height, box.top + box.height + MARGIN) - top),
  };
}

export const MIN_ZOOM = 0.2;
export const MAX_ZOOM = 8;

/**
 * CSS pixels per unit of size at zoom 1: one item fits the room both ways,
 * several fit its width and scroll. `most` keeps small pictures from being
 * blown up.
 */
export function fitScale(items: { width: number; height: number; most: number }[], room: { width: number; height: number }): number {
  if (items.length === 0 || room.width <= 0 || room.height <= 0) return 0;
  const wide = Math.max(...items.map((i) => i.width));
  let scale = room.width / wide;
  if (items.length === 1) scale = Math.min(scale, room.height / items[0].height);
  return Math.min(scale, ...items.map((i) => i.most));
}

/** Canvas pixels per CSS pixel, kept below what WebKit still draws. */
export function pixelRatio(width: number, height: number, wanted: number): number {
  const MOST = 16_000_000;
  return Math.min(wanted, Math.sqrt(MOST / Math.max(1, width * height)));
}
