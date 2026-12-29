import type { ProjectView } from "./types";

export interface FileNode {
  id: string;
  title: string;
  kind: "folder" | "tex" | "file";
  children: FileNode[];
}

/** The project's `.tex` files to choose from: all of them, or (`paperOnly`) the ones the file tree shows. */
export function choosable(project: ProjectView, paperOnly: boolean, hidden: readonly string[]): string[] {
  if (!paperOnly) return project.files;
  const aside = new Set(project.aside);
  return project.files.filter((file) => file === project.current || file === project.root ||
    !aside.has(file) && !hidden.some((folder) => file.startsWith(`${folder}/`)));
}

const natural = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

/** In filtered mode only the backend knows which paths pass the filter. */
export function buildFileTree(
  files: readonly string[],
  project: Pick<ProjectView, "files" | "current" | "root">,
  paperOnly = false,
): FileNode[] {
  const roots: FileNode[] = [];
  const folders = new Map<string, FileNode>();
  const paths = new Set([...files, ...(paperOnly ? [] : project.files), project.current, project.root]);
  for (const path of paths) {
    if (!path) continue;
    const parts = path.split("/");
    const title = parts.pop()!;
    let children = roots;
    let id = "";
    for (const part of parts) {
      id = id ? `${id}/${part}` : part;
      let folder = folders.get(id);
      if (!folder) {
        folder = { id, title: part, kind: "folder", children: [] };
        folders.set(id, folder);
        children.push(folder);
      }
      children = folder.children;
    }
    children.push({ id: path, title, kind: /\.tex$/i.test(title) ? "tex" : "file", children: [] });
  }
  function sort(nodes: FileNode[]): void {
    nodes.sort((a, b) => Number(b.kind === "folder") - Number(a.kind === "folder") || natural.compare(a.title, b.title));
  }
  sort(roots);
  for (const folder of folders.values()) sort(folder.children);
  return roots;
}

export function ancestors(path: string): string[] {
  const parents: string[] = [];
  for (let i = path.indexOf("/"); i >= 0; i = path.indexOf("/", i + 1)) parents.push(path.slice(0, i));
  return parents;
}

/** Match project relative names in both the editor and the outline. */
export function resolveInclude(name: string, files: ReadonlySet<string>, current: string): string | null {
  const parts: string[] = [];
  for (const part of name.trim().split("/")) {
    if (part === ".") continue;
    if (part === "..") {
      if (!parts.pop()) return null;
    } else if (!part || /[\\#]/.test(part)) return null;
    else parts.push(part);
  }
  const file = parts.join("/");
  const path = files.has(file) ? file : `${file}.tex`;
  return path !== current && files.has(path) && /\.tex$/i.test(path) ? path : null;
}

export function readSidebar(key: string): string | null {
  try {
    return localStorage.getItem(`biwrite.sidebar.${key}`);
  } catch {
    return null;
  }
}

export function saveSidebar(key: string, value: string): void {
  try {
    localStorage.setItem(`biwrite.sidebar.${key}`, value);
  } catch {
    // The choice applies to this window only.
  }
}

function validFolder(path: unknown): path is string {
  return typeof path === "string" && !/[\\:\0]/.test(path)
    && path.split("/").every((part) => !!part && part !== "." && part !== "..");
}

export function loadHidden(folder: string): string[] {
  try {
    const paths: unknown = JSON.parse(readSidebar(`hidden.${folder}`) ?? "[]");
    return Array.isArray(paths) ? [...new Set(paths.filter(validFolder))] : [];
  } catch {
    return [];
  }
}

export function saveHidden(folder: string, paths: string[]): void {
  saveSidebar(`hidden.${folder}`, JSON.stringify([...new Set(paths.filter(validFolder))]));
}
