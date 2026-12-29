/** For a panel over the window: the keyboard starts in it, on its Close
 * button. One inside the settings drawer (the key manager) also keeps the
 * rest of the drawer from it, except its own backdrop, just before it. */
export function modal(node: HTMLElement) {
  const before = document.activeElement;
  const drawer = node.parentElement?.closest(".drawer");
  const covered: HTMLElement[] = [];
  for (let at: HTMLElement | null = drawer ? node : null; at && at !== drawer; at = at.parentElement) {
    for (const item of at.parentElement?.children ?? []) {
      if (!(item instanceof HTMLElement) || item === at || item === node.previousElementSibling || item.inert) continue;
      item.inert = true;
      covered.push(item);
    }
  }
  node.querySelector<HTMLElement>("button.close")?.focus({ preventScroll: true });
  return {
    destroy() {
      for (const item of covered) item.inert = false;
      if (drawer && before instanceof HTMLElement) before.focus({ preventScroll: true });
    },
  };
}
