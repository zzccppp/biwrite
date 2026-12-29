/** Ways to set the toolbar, from all labels (0) to icons set close (6). */
export const TIGHTEST = 6;

/** The roomiest way that `fits`, else the tightest. */
export function roomiest(fits: (level: number) => boolean): number {
  for (let level = 0; level < TIGHTEST; level++) if (fits(level)) return level;
  return TIGHTEST;
}
