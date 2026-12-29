import assert from "node:assert/strict";
import test from "node:test";
import { ancestors, buildFileTree, choosable, loadHidden, resolveInclude, saveHidden } from "./fileTree.ts";
import type { ProjectView } from "./types.ts";

const project = { root: "main.tex", current: "text/a.tex", files: ["main.tex", "text/a.tex", "_old/extra.tex"] };

test("folders precede files and both sort naturally at each level", () => {
  const nodes = buildFileTree([
    "Part10/a.tex", "part2/z.tex", "figures/Figure10.pdf", "figures/figure2.pdf",
    "figures/Z/b.tex", "figures/z2/b.tex", "a10.tex", "A2.TEX", "main.tex",
  ], project, true);
  assert.deepEqual(nodes.map(n => n.title), ["figures", "part2", "Part10", "text", "A2.TEX", "a10.tex", "main.tex"]);
  assert.deepEqual(nodes[0].children.map(n => n.title), ["Z", "z2", "figure2.pdf", "Figure10.pdf"]);
  assert.equal(nodes[0].children[0].children[0].id, "figures/Z/b.tex");
  assert.equal(nodes[0].children[2].kind, "file");
  assert.equal(nodes[4].kind, "tex");
  assert.deepEqual(ancestors("a/b/c/name.tex"), ["a", "a/b", "a/b/c"]);
  assert.deepEqual(ancestors("main.tex"), []);
});

test("merge legacy paths once in the full tree without restoring filtered paths in the paper tree", () => {
  const paths = ["text/a.tex", "text/a.tex", "text/new.tex", "refs.bib"];
  const all = buildFileTree(paths, project);
  assert.equal(all.find(n => n.id === "_old")?.children[0].id, "_old/extra.tex");
  assert.deepEqual(all.find(n => n.id === "text")?.children.map(n => n.id), ["text/a.tex", "text/new.tex"]);
  const filtered = buildFileTree([], project, true);
  assert.deepEqual(filtered.map(n => n.title), ["text", "main.tex"]);
  assert.deepEqual(buildFileTree([], { root: "", current: "", files: [] }), []);
});

test("include resolution uses project and source paths, omitting self and paths outside the folder", () => {
  const files = new Set([...project.files, "deep/b.tex"]);
  for (const name of ["deep/b", " ./deep/b.tex ", "././deep/b", "text/../deep/b"]) {
    assert.equal(resolveInclude(name, files, "main.tex"), "deep/b.tex");
  }
  for (const name of ["main", "missing", "/deep/b", "../deep/b", "deep\\b", ""]) {
    assert.equal(resolveInclude(name, files, "main.tex"), null);
  }
});

test("hidden folders persist per project and invalid entries and inaccessible storage are harmless", () => {
  const data = new Map<string, string>();
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => data.set(key, value),
  } });
  try {
    saveHidden("/one", ["notes", "parts/data", "notes"]);
    assert.deepEqual(loadHidden("/one"), ["notes", "parts/data"]);
    assert.deepEqual(loadHidden("/two"), []);
    const key = [...data.keys()][0];
    assert.ok(key.startsWith("biwrite.sidebar."));
    for (const value of ["null", "123", "{}", "{broken", '"folder"']) {
      data.set(key, value);
      assert.deepEqual(loadHidden("/one"), []);
    }
    data.set(key, JSON.stringify(["a", {}, null, 2, "", "..", "../b", "c/..", ".", "/x", "x//b", "C:\\a", "a", "中文/图"]));
    assert.deepEqual(loadHidden("/one"), ["a", "中文/图"]);
    Object.defineProperty(globalThis, "localStorage", { configurable: true, get() { throw Error("unavailable"); } });
    assert.deepEqual(loadHidden("/one"), []);
    saveHidden("/one", ["a"]);
  } finally {
    if (original) Object.defineProperty(globalThis, "localStorage", original);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
});

test("the file chooser leaves out what the tree does, never the open or main file", () => {
  const all = { ...project, files: ["main.tex", "text/a.tex", "text/b.tex", "_old/extra.tex", "_old/more.tex"], aside: ["_old/extra.tex", "_old/more.tex"] } as unknown as ProjectView;
  assert.deepEqual(choosable(all, false, ["text"]), all.files);
  assert.deepEqual(choosable(all, true, []), ["main.tex", "text/a.tex", "text/b.tex"]);
  assert.deepEqual(choosable(all, true, ["text"]), ["main.tex", "text/a.tex"]);
  assert.deepEqual(choosable({ ...all, current: "_old/more.tex" }, true, ["text"]), ["main.tex", "_old/more.tex"]);
});
