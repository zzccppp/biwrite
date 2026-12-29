const OFFSCREEN_CANVASES = 2;

/** Keep the nearest completed pages ready for short reversals. */
export function pagesOutsideRenderWindow(
  rendered: ReadonlyMap<number, { done: boolean }>,
  visible: ReadonlySet<number>,
): number[] {
  const evict: number[] = [];
  const completed: { page: number; distance: number }[] = [];
  for (const [page, entry] of rendered) {
    if (visible.has(page)) continue;
    if (!entry.done || visible.size === 0) {
      evict.push(page);
      continue;
    }
    let distance = Infinity;
    for (const near of visible) distance = Math.min(distance, Math.abs(near - page));
    completed.push({ page, distance });
  }
  completed.sort((a, b) => a.distance - b.distance);
  return evict.concat(completed.slice(OFFSCREEN_CANVASES).map(({ page }) => page));
}
